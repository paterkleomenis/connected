//! Windows Firewall rules for mDNS discovery and QUIC transfers.
//!
//! Rules are created from an elevated child process launched through UAC, so
//! the app itself never runs with administrator privileges.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use ::windows_firewall::{Action, Direction, FirewallRule, Port, Protocol, get_rule};

pub const INSTALL_ARG: &str = "--install-firewall-rules";

/// Whether the UI should ask the user before triggering UAC.
static PROMPT_PENDING: AtomicBool = AtomicBool::new(false);

pub fn prompt_pending() -> bool {
    PROMPT_PENDING.load(Ordering::Relaxed)
}

fn set_prompt_pending(pending: bool) {
    PROMPT_PENDING.store(pending, Ordering::Relaxed);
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

fn report_current_warning() {
    let exe = std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "Connected".to_string());
    report_warning(&exe);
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

fn create_rules(exe_path: &str) -> bool {
    let mut ok = true;
    for def in &RULES {
        let mut rule = FirewallRule::builder()
            .name(def.name)
            .action(Action::Allow)
            .direction(def.direction)
            .enabled(true)
            .description(def.description)
            .protocol(Protocol::Udp)
            .application_name(exe_path)
            .build();

        if let Some(ports) = def.local_ports {
            rule.set_local_ports(Some(ports.into_iter().map(Port::from).collect()));
        }
        if let Some(ports) = def.remote_ports {
            rule.set_remote_ports(Some(ports.into_iter().map(Port::from).collect()));
        }

        if let Err(error) = rule.add_or_update() {
            eprintln!(
                "Failed to add/update firewall rule \"{}\": {}",
                def.name, error
            );
            ok = false;
        }
    }
    ok
}

fn request_elevation(exe_path: &std::path::Path) -> bool {
    let exe = exe_path.to_string_lossy();
    let safe_exe = exe.replace('\'', "''");
    let command = format!(
        "Start-Process -FilePath '{}' -ArgumentList '{}' -Verb RunAs -Wait -WindowStyle Hidden",
        safe_exe, INSTALL_ARG
    );
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let powershell = format!(
        "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        system_root
    );

    Command::new(powershell)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", &command])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or_else(|error| {
            tracing::warn!("Failed to launch PowerShell for UAC elevation: {}", error);
            false
        })
}

pub fn run_install_and_exit() -> ! {
    let exe_path = match std::env::current_exe() {
        Ok(path) if !path.as_os_str().is_empty() => path,
        _ => {
            eprintln!(
                "Cannot determine executable path; refusing to create unrestricted firewall rules"
            );
            std::process::exit(1);
        }
    };
    let code = if create_rules(&exe_path.to_string_lossy()) {
        0
    } else {
        1
    };
    std::process::exit(code);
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
        return;
    }

    tracing::info!("Firewall rules are missing or incorrect — waiting for user approval");
    set_prompt_pending(true);
}

pub fn decline_rules() {
    report_current_warning();
    set_prompt_pending(false);
}

/// Run the elevated install after user approval.
pub fn install_rules() {
    if !prompt_pending() {
        return;
    }
    set_prompt_pending(false);

    std::thread::Builder::new()
        .name("firewall-install".into())
        .spawn(|| {
            let exe_path = match std::env::current_exe() {
                Ok(path) => path,
                Err(error) => {
                    tracing::warn!("Cannot determine exe path for firewall rules: {}", error);
                    return;
                }
            };
            let exe = exe_path.to_string_lossy();

            if request_elevation(&exe_path) && rules_ok(&exe) {
                tracing::info!("Firewall rules installed successfully");
            } else {
                report_warning(&exe);
            }
        })
        .ok();
}
