//! Helpers for handing off between Connected Desktop and Connected Server & CLI.
//!
//! The actual mode transition is performed by the `connected` CLI so the same
//! logic also works from a terminal. Desktop only starts that helper and then
//! exits when the helper asks it to over the single-instance IPC socket.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn find_sibling_or_path(name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn mode_switch_log_path() -> PathBuf {
    let base = dirs::state_dir()
        .or_else(|| dirs::data_local_dir().map(|dir| dir.join("state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("connected").join("mode-switch.log")
}

fn spawn_connected_cli(args: &[&str], log_path: &Path) -> Result<(), String> {
    let executable = find_sibling_or_path("connected").ok_or_else(|| {
        "The `connected` CLI was not found next to Connected Desktop or on PATH. \
         Install the full Connected Linux package to switch modes."
            .to_string()
    })?;
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|error| format!("failed to open {}: {error}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .map_err(|error| format!("failed to prepare mode-switch log: {error}"))?;
    let mut child = Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|error| format!("failed to start mode switch: {error}"))?;

    let log_hint = log_path.display().to_string();
    std::thread::spawn(move || {
        let Ok(status) = child.wait() else {
            return;
        };
        if !status.success() {
            crate::state::add_notification(
                "Mode Switch Failed",
                &format!("Connected could not switch modes. Details are written to {log_hint}."),
                "",
            );
            crate::state::notify_ui_state_changed();
        }
    });
    Ok(())
}

pub fn supported() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    if connected_core::update::is_running_as_appimage()
        || connected_core::update::is_installed_via_flatpak()
    {
        return false;
    }
    find_sibling_or_path("connected").is_some() && find_sibling_or_path("connectedd").is_some()
}

pub fn begin_switch_to_server() -> Result<(), String> {
    if !supported() {
        return Err(
            "Switching to Server mode is only available in the full Connected Linux package (Desktop + Server & CLI)."
                .to_string(),
        );
    }
    if find_sibling_or_path("connected").is_none() {
        return Err(
            "The `connected` CLI was not found next to Connected Desktop or on PATH. \
             Install the full Connected Linux package to switch to Server mode."
                .to_string(),
        );
    }
    if find_sibling_or_path("connectedd").is_none() {
        return Err(
            "`connectedd` was not found next to Connected Desktop or on PATH. \
             Install the full Connected Linux package to switch to Server mode."
                .to_string(),
        );
    }
    spawn_connected_cli(&["mode", "server"], &mode_switch_log_path())
}

pub fn begin_switch_to_desktop() -> Result<(), String> {
    if !supported() {
        return Err(
            "Switching modes requires the full Connected Linux package (Desktop + Server & CLI). AppImage, Flatpak, and non-Linux builds are Desktop-only."
                .to_string(),
        );
    }
    spawn_connected_cli(&["mode", "desktop", "--launch"], &mode_switch_log_path())
}

pub fn mode_switch_log_hint() -> String {
    mode_switch_log_path().display().to_string()
}
