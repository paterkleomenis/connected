//! Daemon configuration file.

use crate::hooks::{HookEvent, validate_hook};
use anyhow::{Context, Result, bail};
use connected_core::ShareMode;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

pub const DEFAULT_PORT: u16 = connected_core::DEFAULT_QUIC_PORT;
pub const DEFAULT_HISTORY_LIMIT: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    pub event: HookEvent,
    pub command: Vec<String>,
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

fn default_hook_timeout() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareConfig {
    /// Stable identifier used on the wire and in CLI commands.
    pub id: String,
    /// Human-readable name shown on paired devices.
    pub name: String,
    /// Absolute path, or relative to the config file directory.
    pub path: PathBuf,
    /// Access mode. Read-only shares are supported in this release.
    #[serde(default = "default_share_mode")]
    pub mode: ShareMode,
}

fn default_share_mode() -> ShareMode {
    ShareMode::ReadOnly
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Device name advertised to peers. Defaults to the host name.
    pub name: Option<String>,
    /// QUIC/UDP listen port. Defaults to the stable Connected port.
    pub port: Option<u16>,
    /// IP address to bind and advertise. Defaults to all IPv4 interfaces.
    pub bind: Option<IpAddr>,
    /// Directory for received files. Defaults to `<data>/inbox`.
    pub inbox: Option<PathBuf>,
    /// Number of completed/failed/cancelled records kept in history.
    pub history_limit: Option<usize>,
    /// Tracing filter (for example `info` or `connected_core=debug`).
    pub log_level: Option<String>,
    /// Override for the local control socket path.
    pub socket: Option<PathBuf>,
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
    #[serde(default)]
    pub shares: Vec<ShareConfig>,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        if let Some(name) = &self.name
            && (name.trim().is_empty() || name.chars().any(char::is_control))
        {
            bail!("name must be non-empty and must not contain control characters");
        }
        if self.port == Some(0) {
            bail!("port must not be zero");
        }
        if let Some(limit) = self.history_limit
            && !(1..=100_000).contains(&limit)
        {
            bail!("history_limit must be between 1 and 100000");
        }
        if let Some(level) = &self.log_level
            && level.trim().is_empty()
        {
            bail!("log_level must not be empty");
        }
        if let Some(inbox) = &self.inbox
            && inbox.as_os_str().is_empty()
        {
            bail!("inbox must not be empty");
        }
        if let Some(socket) = &self.socket
            && socket.as_os_str().is_empty()
        {
            bail!("socket must not be empty");
        }
        for (index, hook) in self.hooks.iter().enumerate() {
            validate_hook(hook).with_context(|| format!("invalid hook at index {index}"))?;
        }
        let mut share_ids = HashSet::new();
        for (index, share) in self.shares.iter().enumerate() {
            let context = || format!("invalid share at index {index}");
            if share.id.is_empty()
                || share.id == "inbox"
                || !share
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                bail!(
                    "{}: id must be non-empty ASCII letters/digits/-/_ and must not be 'inbox'",
                    context()
                );
            }
            if !share_ids.insert(share.id.clone()) {
                bail!("{}: duplicate share id '{}'", context(), share.id);
            }
            if share.name.trim().is_empty() || share.name.chars().any(char::is_control) {
                bail!(
                    "{}: name must be non-empty without control characters",
                    context()
                );
            }
            if share.path.as_os_str().is_empty() {
                bail!("{}: path must not be empty", context());
            }
            if share.mode != ShareMode::ReadOnly {
                bail!(
                    "{}: share mode '{}' is not supported yet; use 'read_only'",
                    context(),
                    share.mode.as_str()
                );
            }
        }
        Ok(())
    }

    pub fn resolved_name(&self) -> String {
        self.name.clone().unwrap_or_else(default_hostname)
    }

    pub fn resolved_port(&self) -> u16 {
        self.port.unwrap_or(DEFAULT_PORT)
    }

    pub fn resolved_bind(&self) -> IpAddr {
        self.bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    pub fn resolved_history_limit(&self) -> usize {
        self.history_limit.unwrap_or(DEFAULT_HISTORY_LIMIT)
    }

    pub fn resolved_log_level(&self) -> String {
        self.log_level.clone().unwrap_or_else(|| "info".to_string())
    }
}

pub fn default_hostname() -> String {
    if let Ok(name) = std::env::var("HOSTNAME")
        && !name.trim().is_empty()
    {
        return name.trim().to_string();
    }
    if let Ok(name) = std::fs::read_to_string("/etc/hostname")
        && !name.trim().is_empty()
    {
        return name.trim().to_string();
    }
    "connected-daemon".to_string()
}

/// Load the configuration file. A missing file is not an error and produces
/// defaults; malformed TOML or invalid values are errors.
pub fn load_config(path: &Path) -> Result<Config> {
    let config = match std::fs::read_to_string(path) {
        Ok(contents) => toml::from_str::<Config>(&contents)
            .with_context(|| format!("failed to parse config {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read config {}", path.display()));
        }
    };
    config
        .validate()
        .with_context(|| format!("invalid config {}", path.display()))?;
    Ok(config)
}

pub fn example_config() -> &'static str {
    r#"# Connected headless daemon configuration.
# Restart the daemon after changing this file.

# Device name shown on paired phones and desktops. Defaults to the host name.
# name = "nas"

# QUIC/UDP port. Peers discover the actual bound port over mDNS; keeping the
# default stable makes firewall rules simple.
# port = 47999

# Address to bind and advertise. Defaults to all IPv4 interfaces.
# bind = "0.0.0.0"

# Where received files are stored. Absolute paths are recommended; relative
# paths resolve against this config file's directory.
# inbox = "/srv/connected/inbox"

# Number of completed, failed, or cancelled transfers retained in history.
# history_limit = 500

# Tracing filter: info, debug, or module-specific directives such as
# "info,connected_core=debug".
# log_level = "info"

# Local CLI socket override. Defaults to
# $XDG_RUNTIME_DIR/connected-daemon.sock.
# socket = "/run/user/1000/connected-daemon.sock"

# Read-only named shares. Paired devices with the `shares.read` grant can
# browse and download from them through the Files browser. The built-in inbox
# is exposed separately with the `inbox.read` grant.
#
# [[shares]]
# id = "photos"
# name = "Photos"
# path = "/srv/photos"
# mode = "read_only"

# Optional local hooks. Commands run directly (no shell) as the daemon user.
# Arguments are literal values; placeholders are documented in daemon/README.md.
#
# [[hooks]]
# event = "transfer.received"          # transfer.received | transfer.failed | device.trusted | device.unpaired
# command = ["/usr/local/bin/import-file", "{path}", "{peer}"]
# timeout_secs = 60
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_fields_and_invalid_basic_values() {
        assert!(toml::from_str::<Config>("unknown_field = true").is_err());

        let mut config = Config {
            port: Some(0),
            ..Config::default()
        };
        assert!(config.validate().is_err());
        config.port = Some(47999);
        config.history_limit = Some(0);
        assert!(config.validate().is_err());
        config.history_limit = Some(1);
        config.name = Some("   ".to_string());
        assert!(config.validate().is_err());
        config.name = Some("nas".to_string());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validates_read_only_share_configuration() {
        let share = |id: &str, name: &str, mode: ShareMode| ShareConfig {
            id: id.to_string(),
            name: name.to_string(),
            path: PathBuf::from("/srv/share"),
            mode,
        };
        let mut config = Config {
            shares: vec![share("photos", "Photos", ShareMode::ReadOnly)],
            ..Config::default()
        };
        assert!(config.validate().is_ok());

        config.shares[0].id = "inbox".to_string();
        assert!(config.validate().is_err());
        config.shares[0].id = "bad id".to_string();
        assert!(config.validate().is_err());
        config.shares[0].id = "photos".to_string();
        config
            .shares
            .push(share("photos", "Duplicate", ShareMode::ReadOnly));
        assert!(config.validate().is_err());
        config.shares.pop();
        config.shares[0].mode = ShareMode::ReadWrite;
        assert!(config.validate().is_err());
        config.shares[0].mode = ShareMode::ReadOnly;
        config.shares[0].name = "  ".to_string();
        assert!(config.validate().is_err());
    }

    #[test]
    fn validates_hook_executable_placeholders_and_timeout() {
        let mut config = Config {
            hooks: vec![HookConfig {
                event: HookEvent::TransferReceived,
                command: vec!["relative-tool".to_string(), "{path}".to_string()],
                timeout_secs: 60,
            }],
            ..Config::default()
        };
        assert!(config.validate().is_err());

        config.hooks[0].command = vec!["/bin/echo".to_string(), "{path}".to_string()];
        assert!(config.validate().is_ok());

        config.hooks[0].command[1] = "{not_a_field}".to_string();
        assert!(config.validate().is_err());

        config.hooks[0].command = vec!["/bin/echo".to_string()];
        config.hooks[0].timeout_secs = 0;
        assert!(config.validate().is_err());
    }
}
