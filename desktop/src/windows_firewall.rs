//! Windows Firewall rules for mDNS discovery and QUIC transfers.
//!
//! Rules are created from an elevated PowerShell process launched through UAC,
//! so the app itself never runs with administrator privileges. We elevate
//! Windows PowerShell rather than the packaged app executable because a
//! `runas` launch does not inherit the app's package identity, and the
//! `WindowsApps` ACLs only permit executing the packaged exe from a process
//! that has package identity.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use ::windows_firewall::{Action, Direction, Protocol, get_rule};

/// Whether the UI should ask the user before triggering UAC.
static PROMPT_PENDING: AtomicBool = AtomicBool::new(false);
/// Whether an elevated install thread is currently running.
static INSTALL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

const SETUP_UNKNOWN: u8 = 0;
const SETUP_NEEDED: u8 = 1;
const SETUP_DONE: u8 = 2;

/// Result of the startup firewall rule check.
static SETUP_STATE: AtomicU8 = AtomicU8::new(SETUP_UNKNOWN);

pub fn prompt_pending() -> bool {
    PROMPT_PENDING.load(Ordering::Relaxed)
}

/// Whether the firewall rules are missing and should be offered in Settings.
pub fn setup_needed() -> bool {
    SETUP_STATE.load(Ordering::Relaxed) == SETUP_NEEDED
}

pub fn install_in_progress() -> bool {
    INSTALL_IN_PROGRESS.load(Ordering::Relaxed)
}

fn set_prompt_pending(pending: bool) {
    PROMPT_PENDING.store(pending, Ordering::Relaxed);
    crate::state::notify_ui_state_changed();
}

fn set_setup_state(state: u8) {
    SETUP_STATE.store(state, Ordering::Relaxed);
    crate::state::notify_ui_state_changed();
}

fn report_warning(exe_path: &str) {
    let message = format!(
        "Connected couldn't set up its Windows Firewall rules, so other devices may not be \
         able to discover or connect to this PC. If you experience connectivity issues, \
         allow \"{exe_path}\" through Windows Firewall for UDP traffic."
    );
    tracing::warn!("{message}");
    crate::state::add_notification("Firewall Setup", &message, "");
}

struct RuleDef {
    name: &'static str,
    direction: Direction,
    description: &'static str,
    local_ports: Option<[u16; 1]>,
    remote_ports: Option<[u16; 1]>,
}

const RULES: [RuleDef; 4] = [
    RuleDef {
        name: "Connected Desktop (mDNS) - Inbound",
        direction: Direction::In,
        description: "Allow Connected Desktop to receive mDNS traffic for local network discovery.",
        local_ports: Some([5353]),
        remote_ports: None,
    },
    RuleDef {
        name: "Connected Desktop (mDNS) - Outbound",
        direction: Direction::Out,
        description: "Allow Connected Desktop to send mDNS queries for local network discovery.",
        local_ports: None,
        remote_ports: Some([5353]),
    },
    RuleDef {
        name: "Connected Desktop (QUIC) - Inbound",
        direction: Direction::In,
        description: "Allow Connected Desktop to receive incoming connections from paired devices.",
        local_ports: None,
        remote_ports: None,
    },
    RuleDef {
        name: "Connected Desktop (QUIC) - Outbound",
        direction: Direction::Out,
        description: "Allow Connected Desktop to connect to paired devices.",
        local_ports: None,
        remote_ports: None,
    },
];

fn rules_ok(exe_path: &str) -> bool {
    RULES.iter().all(|def| {
        let Ok(rule) = get_rule(def.name) else {
            return false;
        };
        *rule.enabled()
            && *rule.action() == Action::Allow
            && *rule.direction() == def.direction
            && rule.protocol().as_ref() == Some(&Protocol::Udp)
            && rule
                .application_name()
                .as_deref()
                .is_some_and(|app| app.eq_ignore_ascii_case(exe_path))
    })
}

fn powershell_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Build the PowerShell script run elevated to install the firewall rules.
fn install_script(exe_path: &str) -> String {
    use std::fmt::Write as _;

    let mut script = String::from("$ErrorActionPreference = 'Stop'\ntry {\n");
    let _ = writeln!(script, "$program = {}", powershell_literal(exe_path));

    for def in &RULES {
        let name = powershell_literal(def.name);
        let description = powershell_literal(def.description);
        let direction = match def.direction {
            Direction::In => "Inbound",
            Direction::Out => "Outbound",
            Direction::Max => continue,
        };

        let _ = writeln!(
            script,
            "Get-NetFirewallRule -DisplayName {name} -ErrorAction SilentlyContinue | \
             Remove-NetFirewallRule -ErrorAction Stop"
        );
        let _ = write!(
            script,
            "New-NetFirewallRule -DisplayName {name} -Direction {direction} \
             -Action Allow -Enabled True -Profile Any -Protocol UDP -Program $program \
             -Description {description}"
        );
        if let Some([port]) = def.local_ports {
            let _ = write!(script, " -LocalPort {port}");
        }
        if let Some([port]) = def.remote_ports {
            let _ = write!(script, " -RemotePort {port}");
        }
        script.push_str(" | Out-Null\n");
    }

    script.push_str("exit 0\n} catch {\n    exit 1\n}\n");
    script
}

fn elevated_powershell_args(script: &str) -> String {
    let escaped = script.replace('"', "\\\"");
    format!(
        "-NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -Command \"{escaped}\""
    )
}

fn request_elevation(exe_path: &std::path::Path) -> bool {
    let exe = exe_path.to_string_lossy();
    let script = install_script(&exe);
    let elevated_args = elevated_powershell_args(&script);

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let powershell = format!(
        "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        system_root
    );
    let command = format!(
        "try {{ $p = Start-Process -FilePath {} -ArgumentList {} -Verb RunAs -PassThru -Wait -WindowStyle Hidden -ErrorAction Stop; exit $p.ExitCode }} catch {{ exit 1 }}",
        powershell_literal(&powershell),
        powershell_literal(&elevated_args)
    );

    Command::new(&powershell)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", &command])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or_else(|error| {
            tracing::warn!("Failed to launch PowerShell for UAC elevation: {}", error);
            false
        })
}

/// Check the rules once at startup.
pub fn ensure_rules() {
    let exe_path = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!("Cannot determine exe path for firewall rules: {}", error);
            return;
        }
    };
    let exe = exe_path.to_string_lossy();

    if rules_ok(&exe) {
        tracing::debug!("Firewall rules already configured correctly");
        set_prompt_pending(false);
        set_setup_state(SETUP_DONE);
        return;
    }

    tracing::info!("Firewall rules are missing or incorrect — waiting for user approval");
    let dismissed = crate::state::get_firewall_prompt_dismissed_setting();
    set_prompt_pending(!dismissed);
    set_setup_state(SETUP_NEEDED);
}

pub fn decline_rules() {
    crate::state::set_firewall_prompt_dismissed_setting(true);
    crate::state::add_notification(
        "Firewall Setup",
        "You can set up the Windows Firewall rules anytime in Settings.",
        "",
    );
    set_prompt_pending(false);
}

/// Run the elevated install after user approval.
pub fn install_rules() {
    if INSTALL_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        return;
    }
    set_prompt_pending(false);

    let spawned = std::thread::Builder::new()
        .name("firewall-install".into())
        .spawn(|| {
            let exe_path = match std::env::current_exe() {
                Ok(path) => path,
                Err(error) => {
                    tracing::warn!("Cannot determine exe path for firewall rules: {}", error);
                    INSTALL_IN_PROGRESS.store(false, Ordering::Release);
                    return;
                }
            };
            let exe = exe_path.to_string_lossy();

            if request_elevation(&exe_path) && rules_ok(&exe) {
                tracing::info!("Firewall rules installed successfully");
                crate::state::set_firewall_prompt_dismissed_setting(false);
                set_setup_state(SETUP_DONE);
            } else {
                report_warning(&exe);
            }
            INSTALL_IN_PROGRESS.store(false, Ordering::Release);
        });
    if let Err(error) = spawned {
        tracing::warn!("Failed to spawn firewall install thread: {}", error);
        INSTALL_IN_PROGRESS.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_literal_escapes_single_quotes() {
        assert_eq!(
            powershell_literal(r"C:\it's\app.exe"),
            r"'C:\it''s\app.exe'"
        );
    }

    #[test]
    fn install_script_creates_every_rule_for_the_program() {
        let script = install_script(r"C:\Program Files\WindowsApps\App\connected-desktop.exe");
        assert_eq!(script.matches("New-NetFirewallRule").count(), RULES.len());
        assert!(
            script.contains(r"$program = 'C:\Program Files\WindowsApps\App\connected-desktop.exe'")
        );
        assert!(script.contains("-Program $program"));
        assert!(script.contains("-Direction Inbound"));
        assert!(script.contains("-Direction Outbound"));
        assert!(script.contains("-LocalPort 5353"));
        assert!(script.contains("-RemotePort 5353"));
    }

    #[test]
    fn elevated_args_pass_the_script_as_plain_quoted_command() {
        let script = "Write-Output \"hello\"; exit 0";
        let args = elevated_powershell_args(script);
        assert!(args.contains("-Command \""));
        assert!(args.contains("Write-Output \\\"hello\\\"; exit 0"));
    }
}
