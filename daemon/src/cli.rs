//! Command-line client for the Connected headless daemon.

use crate::ipc::{
    DeviceInfo, PairingRequestInfo, PairingState, PairingTarget, Request, Response, StatusInfo,
    TransferInfo, TransferStatus,
};
use crate::paths::{RuntimeContext, RuntimeOverrides, resolve_config_file, resolve_context};
use crate::transport::{self, ClientError};
use clap::{Parser, Subcommand, ValueEnum};
use connected_core::AppMode;
use connected_core::mode;
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const EXIT_FAILURE: i32 = 1;
const EXIT_DAEMON_UNAVAILABLE: i32 = 3;
const EXIT_REQUEST_FAILED: i32 = 4;
const EXIT_TRANSFER_FAILED: i32 = 5;
const PAIR_POLL_INTERVAL: Duration = Duration::from_millis(200);
const SEND_POLL_INTERVAL: Duration = Duration::from_millis(200);
const LISTEN_POLL_INTERVAL: Duration = Duration::from_millis(500);
const PAIR_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Parser)]
#[command(
    name = "connected",
    version,
    about = "Control the Connected server",
    long_about = "Control the Connected server: setup, pairing, files, shares, grants, service controls, and live events.\n\nRun `connected help` for a friendly guide with examples.",
    after_help = "Run `connected help` for a friendly guide, or `connected help <command>` for details.",
    disable_help_subcommand = true
)]
struct Cli {
    /// Path to the daemon TOML configuration file.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Override the local daemon socket path.
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// Emit machine-readable JSON instead of human-oriented output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Explain every command in plain language, with examples.
    Help {
        /// Optional command to explain in detail (for example: stop, pair, grants).
        topic: Option<String>,
    },
    /// One-command server setup: workspace, config, service, and optional pairing.
    Setup {
        /// Optional server display name (same as --name).
        #[arg(value_name = "NAME", conflicts_with = "name")]
        display_name: Option<String>,
        /// Accept all defaults without prompting (implies no interactive pairing).
        #[arg(long)]
        yes: bool,
        /// Server display name. Defaults to this machine's hostname.
        #[arg(long)]
        name: Option<String>,
        /// QUIC/UDP port. Defaults to 47999.
        #[arg(long)]
        port: Option<u16>,
        /// Inbox directory. Defaults to ~/Connected/Inbox.
        #[arg(long, value_name = "DIR")]
        inbox: Option<PathBuf>,
        /// Read-only shared directory. Defaults to ~/Connected/Share.
        #[arg(long, value_name = "DIR")]
        share: Option<PathBuf>,
        /// Do not write or start the systemd user service.
        #[arg(long)]
        no_service: bool,
        /// Replace an existing configuration file.
        #[arg(long)]
        force: bool,
        /// Wait for and approve the first device immediately after setup.
        #[arg(long)]
        pair: bool,
    },
    /// Show local server status, or a trusted server's status when a device is given.
    Status {
        /// Trusted server device name, ID, or unique ID prefix.
        device: Option<String>,
    },
    /// List discovered and trusted devices.
    Devices,
    /// Pair with a device. Run with no arguments to wait for and approve pairing requests.
    Pair {
        /// Device name, device ID, or unique ID prefix from `connected devices`.
        #[arg(conflicts_with_all = ["listen", "addr"])]
        target: Option<String>,
        /// Explicit target address (ip:port) when discovery is unavailable.
        #[arg(long, value_name = "IP:PORT", conflicts_with = "listen")]
        addr: Option<String>,
        /// Explicitly wait for incoming pairing requests (same as running `pair` with no target).
        #[arg(long)]
        listen: bool,
    },
    /// Approve a pending pairing request by fingerprint or unique fingerprint prefix.
    Approve {
        /// Fingerprint or unique fingerprint prefix from `connected requests`.
        fingerprint: String,
    },
    /// Reject a pending pairing request by fingerprint or unique fingerprint prefix.
    Reject {
        /// Fingerprint or unique fingerprint prefix from `connected requests`.
        fingerprint: String,
    },
    /// List pending incoming pairing requests.
    Requests {
        #[command(subcommand)]
        action: Option<RequestsAction>,
    },
    /// Remove trust from a paired device.
    #[command(visible_alias = "forget")]
    Unpair {
        /// Device name, device ID, or unique ID prefix.
        selector: String,
    },
    /// List or replace optional server grants for trusted devices.
    Grants {
        #[command(subcommand)]
        action: Option<GrantsAction>,
    },
    /// Send files or directories to a trusted online device.
    Send {
        /// Trusted device name, device ID, or unique ID prefix.
        selector: String,
        /// Files and/or directories to send.
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Explicit target address (ip:port) when discovery is unavailable.
        #[arg(long, value_name = "IP:PORT")]
        addr: Option<String>,
        /// Return immediately with transfer IDs instead of following progress.
        #[arg(long)]
        detach: bool,
    },
    /// Show active transfers and persisted transfer history.
    Transfers {
        /// Only show active transfers.
        #[arg(long)]
        active: bool,
        /// Maximum number of records to show.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Cancel an active transfer by ID or unique ID prefix.
    Cancel { transfer_id: String },
    /// Start the server service.
    Start,
    /// Stop the running server.
    Stop,
    /// Restart the server service.
    Restart,
    /// Show server logs and follow new messages (Ctrl-C stops only the log view).
    Logs {
        /// Number of recent log lines to show first.
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
        /// Print logs and exit instead of following.
        #[arg(long)]
        no_follow: bool,
    },
    /// Enable automatic startup at login.
    Enable {
        #[arg(value_enum)]
        target: EnableTarget,
    },
    /// Disable automatic startup at login (does not stop the running server).
    Disable {
        #[arg(value_enum)]
        target: EnableTarget,
    },
    /// Show whether automatic startup is enabled.
    Autostart,
    /// Show or switch between Desktop and Server modes.
    Mode {
        #[command(subcommand)]
        action: Option<ModeAction>,
    },
    /// Stream live daemon events as JSON lines.
    Events,
    /// Create or validate the daemon configuration file.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Low-level service command kept for compatibility; use start/stop/restart instead.
    #[command(hide = true)]
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EnableTarget {
    /// Start the Connected server automatically at login.
    Autostart,
}

#[derive(Debug, Subcommand)]
enum ModeAction {
    /// Show the current mode and desktop-session detection.
    Status,
    /// Switch this computer to Desktop mode.
    Desktop {
        /// Launch Connected Desktop after switching (default).
        #[arg(long, conflicts_with = "no_launch")]
        launch: bool,
        /// Do not launch Connected Desktop after switching.
        #[arg(long)]
        no_launch: bool,
    },
    /// Switch this computer to headless Server & CLI mode.
    Server,
}

#[derive(Debug, Subcommand)]
enum RequestsAction {
    /// List pending pairing requests.
    List,
    /// Approve a pending request by fingerprint or unique fingerprint prefix.
    Approve { fingerprint: String },
    /// Reject a pending request by fingerprint or unique fingerprint prefix.
    Reject { fingerprint: String },
}

#[derive(Debug, Subcommand)]
enum GrantsAction {
    /// List optional server grants for every trusted device.
    List,
    /// Replace a device's grants (status.read, shares.read, inbox.read).
    Set {
        /// Device name, device ID, or unique ID prefix.
        selector: String,
        /// Optional grants; file send/receive is implicit in being trusted.
        #[arg(value_name = "CAPABILITY")]
        capabilities: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonAction {
    /// Ask the running daemon to shut down.
    Stop,
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Write an example configuration file.
    Init {
        /// Overwrite an existing configuration file.
        #[arg(long)]
        force: bool,
    },
    /// Validate the configuration file and resolved paths.
    Check,
}

#[derive(Debug)]
struct CliFailure {
    code: i32,
    message: String,
}

impl CliFailure {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<ClientError> for CliFailure {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Unavailable(message) => {
                let mode_hint = if mode::detect_mode() == AppMode::Desktop && desktop_socket_alive()
                {
                    " Connected is running in Desktop mode; run `connected mode server` to switch to Server & CLI mode."
                } else {
                    ""
                };
                Self::new(
                    EXIT_DAEMON_UNAVAILABLE,
                    format!(
                        "cannot reach connectedd: {message}; is the daemon running? \
                         Try `systemctl --user start connected-daemon`.{mode_hint}"
                    ),
                )
            }
            ClientError::Protocol(message) => Self::new(EXIT_DAEMON_UNAVAILABLE, message),
            ClientError::Server { message, .. } => Self::new(EXIT_REQUEST_FAILED, message),
        }
    }
}

#[derive(Clone)]
struct ClientContext {
    socket: PathBuf,
}

impl ClientContext {
    async fn call(&self, request: Request) -> Result<Response, CliFailure> {
        transport::call(&self.socket, request)
            .await
            .map_err(CliFailure::from)
    }
}

pub async fn main() -> i32 {
    let cli = Cli::parse();
    let json_output = cli.json;
    match run(cli).await {
        Ok(()) => 0,
        Err(failure) => {
            if json_output {
                let (message, code) = (failure.message, failure.code);
                eprintln!(
                    "{}",
                    json!({ "error": { "message": message, "exit_code": code } })
                );
            } else {
                eprintln!("error: {}", failure.message);
            }
            failure.code
        }
    }
}

async fn run(cli: Cli) -> Result<(), CliFailure> {
    let Cli {
        config,
        socket,
        json,
        command,
    } = cli;
    let overrides = RuntimeOverrides {
        config: config.clone(),
        socket: socket.clone(),
        ..RuntimeOverrides::default()
    };
    let Some(command) = command else {
        return run_default_entry();
    };

    match command {
        Command::Help { topic } => run_help(topic),
        Command::Config { action } => run_config(config, socket, json, action),
        Command::Setup {
            display_name,
            yes,
            name,
            port,
            inbox,
            share,
            no_service,
            force,
            pair,
        } => {
            run_setup(
                config,
                socket,
                json,
                yes,
                name.or(display_name),
                port,
                inbox,
                share,
                no_service,
                force,
                pair,
            )
            .await
        }
        Command::Pair {
            target,
            addr,
            listen,
        } => {
            // `connected pair` by itself is the easy way to wait for a phone
            // or computer and approve it. `--listen` remains as an alias.
            if listen || (target.is_none() && addr.is_none()) {
                return run_pair_listen(config, socket, json).await;
            }
            let target = match (target, addr) {
                (Some(selector), None) => PairingTarget::Device { selector },
                (None, Some(addr)) => {
                    let address = parse_address(&addr)?;
                    PairingTarget::Address {
                        ip: address.ip(),
                        port: address.port(),
                    }
                }
                (Some(_), Some(_)) => {
                    return Err(CliFailure::new(
                        EXIT_REQUEST_FAILED,
                        "specify either a device selector or --addr, not both",
                    ));
                }
                (None, None) => unreachable!("handled as listen above"),
            };
            let context = client_context(overrides)?;
            run_pair(json, &context, target).await
        }
        Command::Approve { fingerprint } => {
            let context = client_context(overrides)?;
            run_requests(json, &context, RequestsAction::Approve { fingerprint }).await
        }
        Command::Reject { fingerprint } => {
            let context = client_context(overrides)?;
            run_requests(json, &context, RequestsAction::Reject { fingerprint }).await
        }
        Command::Start => run_start(json, overrides).await,
        Command::Stop => run_stop(json, overrides).await,
        Command::Restart => run_restart(json, overrides).await,
        Command::Logs { lines, no_follow } => run_logs(lines, !no_follow),
        Command::Enable {
            target: EnableTarget::Autostart,
        } => run_set_autostart(true, json),
        Command::Disable {
            target: EnableTarget::Autostart,
        } => run_set_autostart(false, json),
        Command::Autostart => run_autostart_status(json),
        Command::Mode { action } => {
            run_mode(action.unwrap_or(ModeAction::Status), config, socket, json).await
        }
        command => {
            let context = client_context(overrides.clone())?;
            match command {
                Command::Status { device } => run_status(json, &context, device).await,
                Command::Devices => run_devices(json, &context).await,
                Command::Requests { action } => {
                    run_requests(json, &context, action.unwrap_or(RequestsAction::List)).await
                }
                Command::Unpair { selector } => run_unpair(json, &context, selector).await,
                Command::Grants { action } => {
                    run_grants(json, &context, action.unwrap_or(GrantsAction::List)).await
                }
                Command::Send {
                    selector,
                    paths,
                    addr,
                    detach,
                } => run_send(json, &context, selector, paths, addr, detach).await,
                Command::Transfers { active, limit } => {
                    run_transfers(json, &context, active, limit).await
                }
                Command::Cancel { transfer_id } => run_cancel(json, &context, transfer_id).await,
                Command::Events => run_events(json, &context).await,
                Command::Daemon { action } => match action {
                    DaemonAction::Stop => run_stop(json, overrides).await,
                },
                _ => unreachable!("handled above"),
            }
        }
    }
}

const SERVICE_NAME: &str = "connected-daemon";

fn help_overview() -> &'static str {
    r#"Connected — private file transfer and server control

GET STARTED
  connected setup                 Set up this PC as a server (workspace, share, service)
  connected status                Show this server's status
  connected help [command]        Explain a command, with examples

PAIR & DEVICES
  connected pair                  Wait for a phone/computer and approve it
  connected pair "My Phone"       Start pairing with a device you can see
  connected devices               List discovered and trusted devices
  connected requests              Show pending pairing requests
  connected approve <fingerprint> Approve a pending request
  connected reject <fingerprint>  Reject a pending request
  connected forget "My Phone"     Remove trust from a device (also: unpair)

FILES & SHARING
  connected send "My Phone" FILE  Send files or folders
  connected transfers             Show active transfers and history
  connected cancel <id>           Cancel an active transfer
  connected grants                Show who can read shares/inbox/status
  connected grants set "My Phone" status.read shares.read
                                  Give server permissions to a device
  connected status "My Server"    Fetch another server's status

SERVER CONTROLS
  connected start                 Start the server service
  connected stop                  Stop the running server
  connected restart               Restart the server service
  connected logs                  Follow server logs (Ctrl-C stops only logs)
  connected autostart             Show whether startup at login is enabled
  connected enable autostart      Start the server automatically at login
  connected disable autostart     Stop starting automatically (server keeps running)

MODE
  connected mode                  Show Desktop/Server mode and detection
  connected mode desktop --launch Switch to Desktop mode and open the app
  connected mode server           Switch to headless Server & CLI mode
  (On Linux, a graphical session defaults to Desktop; a headless machine
   defaults to Server/CLI. Desktop and Server never run at the same time.)

ADVANCED
  connected events                Stream live events as JSON lines
  connected config check          Validate config.toml
  connected config init           Write an example config file

Examples:
  connected setup
  connected pair
  connected send "Pixel 9" ~/Downloads/report.pdf
  connected stop
  connected disable autostart

Run `connected help <command>` for details. Old forms like `connected daemon stop`
and `connected pair --listen` still work.
"#
}

fn help_topic(topic: &str) -> Option<&'static str> {
    let text = match topic.to_ascii_lowercase().as_str() {
        "setup" => {
            r#"connected setup — prepare this PC as a Connected server

Creates ~/Connected/Inbox and ~/Connected/Share, writes config.toml, installs and
starts the systemd user service, and offers to approve the first pairing.

Examples:
  connected setup
  connected setup "Living Room Server"
  connected setup --name "Living Room Server"
  connected setup --inbox /srv/connected/inbox --share /srv/connected/shared
  connected setup --no-service     # config/workspace only; start connectedd yourself
  connected setup --force          # replace existing config

If the config already exists, it is kept unless --force is used."#
        }
        "pair" | "listen" => {
            r#"connected pair — connect a phone or computer

Run with no arguments to wait for incoming pairing requests and approve them
interactively. Put a device name/ID after `pair` to start pairing yourself.
Ctrl-C stops only the approval prompt; the server keeps running.

Examples:
  connected pair                    # wait for a device and approve it
  connected pair "My Phone"         # ask My Phone to pair with this PC
  connected pair --addr 192.168.1.42:47999  # use an address if discovery is blocked

Related: connected requests, connected approve <fingerprint>, connected reject <fingerprint>"#
        }
        "requests" => {
            r#"connected requests — show pending pairing requests

Lists devices waiting for approval with their device name, ID, and fingerprint.
The server is never auto-trusted; approve or reject explicitly.

Examples:
  connected requests
  connected approve <fingerprint-or-prefix>
  connected reject <fingerprint-or-prefix>"#
        }
        "approve" => {
            r#"connected approve — accept a pending pairing request

Uses the device's authenticated fingerprint. A unique prefix is enough.

Example:
  connected requests
  connected approve 8dc6b85d"#
        }
        "reject" => {
            r#"connected reject — decline a pending pairing request

Example:
  connected requests
  connected reject 8dc6b85d"#
        }
        "devices" => {
            r#"connected devices — list discovered and trusted devices

Shows OS, role (server/desktop/mobile), online state, address, and fingerprint.

Example:
  connected devices
  connected --json devices"#
        }
        "status" => {
            r#"connected status — show server status

With no device, shows this daemon's identity, role, address, inbox, and activity.
With a device name, asks the local daemon to fetch authenticated status from that
trusted server (requires its status.read grant).

Examples:
  connected status
  connected status "My Server"
  connected --json status"#
        }
        "send" => {
            r#"connected send — send files or folders to a trusted device

Follows progress until completion unless --detach is used.

Examples:
  connected send "My Phone" ~/Downloads/photo.jpg
  connected send "My Phone" ./folder ./report.pdf
  connected send --detach "My Phone" ./big-video.mkv
  connected --json send "My Phone" ./report.pdf"#
        }
        "transfers" => {
            r#"connected transfers — show active transfers and history

Examples:
  connected transfers
  connected transfers --active
  connected transfers --json --limit 20"#
        }
        "cancel" => {
            r#"connected cancel — cancel an active transfer

Accepts a full transfer ID or a unique prefix.

Example:
  connected transfers --active
  connected cancel 9cf76300"#
        }
        "grants" | "grant" => {
            r#"connected grants — control optional server permissions

Trusted devices can always send/receive files. Server extras are explicit:
  status.read  — Server Info / status
  shares.read  — browse and download configured shares
  inbox.read   — browse and download files in the server inbox

Examples:
  connected grants
  connected grants set "My Phone" status.read shares.read inbox.read
  connected grants set "My Phone" status.read shares.read
  connected grants set "My Phone"    # remove all optional grants"#
        }
        "forget" | "unpair" => {
            r#"connected forget — remove trust from a device

Stops sharing with the device and removes its server grants. The device will
need to pair again. `unpair` is an alias.

Examples:
  connected devices
  connected forget "Old Phone"
  connected unpair "Old Phone""#
        }
        "start" => {
            r#"connected start — start the Connected server service

Starts the systemd user service and waits until the daemon is ready. If the
service is not installed yet, run `connected setup` first.

Example:
  connected start"#
        }
        "stop" => {
            r#"connected stop — stop the running server

Stops the systemd user service, or shuts down a manually started daemon. The
autostart setting is not changed; the server will start again at next login if
autostart is enabled. Use `connected disable autostart` to turn that off.

Example:
  connected stop"#
        }
        "restart" => {
            r#"connected restart — restart the server service

Useful after changing config.toml. Waits until the daemon is ready again.

Example:
  connected restart"#
        }
        "logs" => {
            r#"connected logs — follow server logs

Shows recent log lines and follows new ones. Ctrl-C stops only the log view;
the server keeps running.

Examples:
  connected logs
  connected logs --lines 200
  connected logs --no-follow"#
        }
        "enable" => {
            r#"connected enable autostart — start the server automatically at login

Enables the systemd user service without changing whether it is running now.

Example:
  connected enable autostart"#
        }
        "disable" => {
            r#"connected disable autostart — stop starting automatically at login

The currently running server keeps running. Use `connected stop` to stop it now,
or `connected enable autostart` to turn autostart back on.

Example:
  connected disable autostart
  connected stop"#
        }
        "autostart" => {
            r#"connected autostart — show whether startup at login is enabled

Examples:
  connected autostart
  connected enable autostart
  connected disable autostart"#
        }
        "events" => {
            r#"connected events — stream live daemon events

Events include pairing requests, device trust changes, and transfer activity.
Ctrl-C stops only the stream.

Examples:
  connected events
  connected --json events"#
        }
        "mode" => {
            r#"connected mode — show or switch Desktop/Server mode

On Linux, Connected runs as Desktop when a graphical session is detected
(DISPLAY or WAYLAND_DISPLAY is set), and automatically runs as Server & CLI when
no desktop is available. Desktop and Server keep separate identities, pairings,
and history, and they never run at the same time.

Examples:
  connected mode                  # show current mode and detection
  connected mode server           # stop Desktop, set up/start headless server
  connected mode desktop --launch # stop server, switch to Desktop, open app"#
        }
        "config" => {
            r#"connected config — validate or initialize config.toml manually

Most users should use `connected setup` instead.

Examples:
  connected config check
  connected config init"#
        }
        _ => return None,
    };
    Some(text)
}

fn run_help(topic: Option<String>) -> Result<(), CliFailure> {
    match topic {
        None => {
            print!("{}", help_overview());
            Ok(())
        }
        Some(topic) => match help_topic(topic.trim_start_matches("connected ")) {
            Some(text) => {
                println!("{text}");
                Ok(())
            }
            None => Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                format!(
                    "unknown help topic '{}'. Run `connected help` to see available commands.",
                    topic
                ),
            )),
        },
    }
}

fn systemctl_user_output(args: &[&str]) -> Result<std::process::Output, CliFailure> {
    std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|error| {
            CliFailure::new(EXIT_FAILURE, format!("systemctl is unavailable: {error}"))
        })
}

fn systemctl_error_detail(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim().to_string()
    } else {
        stdout.trim().to_string()
    };
    if detail.is_empty() {
        "no error output".to_string()
    } else {
        detail
    }
}

async fn run_start(json: bool, overrides: RuntimeOverrides) -> Result<(), CliFailure> {
    let context = client_context(overrides)?;
    let output = systemctl_user_output(&["start", SERVICE_NAME])?;
    if !output.status.success() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            format!(
                "could not start the server service: {}. Run `connected setup` if it has not been set up yet.",
                systemctl_error_detail(&output)
            ),
        ));
    }
    if !daemon_ready(&context.socket, Duration::from_secs(8)).await {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "the service was started but the daemon did not become ready; run `connected logs` to inspect it",
        ));
    }
    if json {
        print_json(&json!({ "running": true }))?;
    } else {
        println!("Server started.");
    }
    Ok(())
}

async fn run_stop(json: bool, overrides: RuntimeOverrides) -> Result<(), CliFailure> {
    let explicit_socket = overrides.socket.is_some();
    let mut stopped = if explicit_socket {
        // An explicit --socket targets that daemon directly; tests and custom
        // deployments must not stop the user's systemd service.
        false
    } else {
        matches!(
            systemctl_user_output(&["stop", SERVICE_NAME]),
            Ok(output) if output.status.success()
        )
    };
    if !stopped && let Ok(context) = resolve_context(&overrides) {
        stopped = transport::call(&context.paths.socket_path, Request::Shutdown)
            .await
            .is_ok();
    }
    if json {
        print_json(&json!({ "stopped": stopped }))?;
    } else if stopped {
        println!("Server stopped.");
    } else {
        println!("Server is already stopped.");
    }
    Ok(())
}

async fn run_restart(json: bool, overrides: RuntimeOverrides) -> Result<(), CliFailure> {
    let context = client_context(overrides)?;
    let output = systemctl_user_output(&["restart", SERVICE_NAME])?;
    if !output.status.success() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            format!(
                "could not restart the server service: {}. Run `connected setup` if it has not been set up yet.",
                systemctl_error_detail(&output)
            ),
        ));
    }
    if !daemon_ready(&context.socket, Duration::from_secs(8)).await {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "the service restarted but the daemon did not become ready; run `connected logs` to inspect it",
        ));
    }
    if json {
        print_json(&json!({ "running": true, "restarted": true }))?;
    } else {
        println!("Server restarted.");
    }
    Ok(())
}

fn run_logs(lines: usize, follow: bool) -> Result<(), CliFailure> {
    let mut command = std::process::Command::new("journalctl");
    command
        .args(["--user", "-u", SERVICE_NAME, "-n"])
        .arg(lines.to_string());
    if follow {
        command.arg("-f");
    }
    let status = command.status().map_err(|error| {
        CliFailure::new(EXIT_FAILURE, format!("journalctl is unavailable: {error}"))
    })?;
    if status.success() || status.code() == Some(130) {
        Ok(())
    } else {
        Err(CliFailure::new(
            EXIT_FAILURE,
            "could not read server logs; check `journalctl --user -u connected-daemon`",
        ))
    }
}

fn run_autostart_status(json: bool) -> Result<(), CliFailure> {
    let output = systemctl_user_output(&["is-enabled", SERVICE_NAME])?;
    let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let enabled = matches!(state.as_str(), "enabled" | "enabled-runtime" | "static");
    if json {
        print_json(&json!({
            "autostart": enabled,
            "state": state,
            "known": output.status.success(),
        }))?;
    } else if !output.status.success() && state.is_empty() {
        println!("Autostart is not configured. Run `connected setup` first.");
    } else if enabled {
        println!("Autostart is enabled. The server starts automatically when you log in.");
    } else {
        println!(
            "Autostart is disabled. Run `connected enable autostart` to start automatically at login."
        );
    }
    Ok(())
}

fn run_set_autostart(enable: bool, json: bool) -> Result<(), CliFailure> {
    let verb = if enable { "enable" } else { "disable" };
    let output = systemctl_user_output(&[verb, SERVICE_NAME])?;
    if !output.status.success() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            format!(
                "could not {verb} autostart: {}. Run `connected setup` first if the service is not installed.",
                systemctl_error_detail(&output)
            ),
        ));
    }
    if json {
        print_json(&json!({ "autostart": enable }))?;
    } else if enable {
        println!("Autostart enabled. The server will start automatically when you log in.");
    } else {
        println!(
            "Autostart disabled. The server is still running; use `connected stop` to stop it now."
        );
    }
    Ok(())
}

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

fn find_connected_desktop_executable() -> Option<PathBuf> {
    find_sibling_or_path("connected-desktop")
}

fn desktop_socket_alive() -> bool {
    std::os::unix::net::UnixStream::connect(mode::desktop_ipc_socket()).is_ok()
}

fn request_desktop_quit() -> bool {
    use std::io::Write as _;
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(mode::desktop_ipc_socket()) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    stream.write_all(b"QUIT\n").is_ok()
}

async fn wait_for_desktop_exit(timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let socket_alive = desktop_socket_alive();
        let lock_path = mode::node_lock_path();
        let desktop_lock_held = mode::NodeLock::is_locked_at(&lock_path)
            && mode::node_lock_holder_at(&lock_path)
                .as_deref()
                .is_some_and(|value| value.contains("mode=desktop"));
        if !socket_alive && !desktop_lock_held {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_node_lock_free(path: &Path, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if !mode::NodeLock::is_locked_at(path) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn desktop_quote_executable(path: &Path) -> String {
    let escaped = path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn write_desktop_autostart(executable: &Path) -> Result<(), String> {
    let path = mode::desktop_autostart_path();
    let parent = path
        .parent()
        .ok_or_else(|| "invalid desktop autostart path".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName=Connected\nComment=High-speed, offline, cross-platform ecosystem bridging devices\nExec={} --autostart\nIcon=connected-desktop\nTerminal=false\nCategories=Utility;Network;FileTransfer;\nX-GNOME-Autostart-enabled=true\n",
        desktop_quote_executable(executable)
    );
    std::fs::write(&path, entry)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn suspend_desktop_autostart() -> Result<bool, CliFailure> {
    let path = mode::desktop_autostart_path();
    if !path.exists() {
        return Ok(false);
    }
    let marker = mode::desktop_autostart_suspended_marker();
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            CliFailure::new(
                EXIT_FAILURE,
                format!("failed to create {}: {error}", parent.display()),
            )
        })?;
    }
    std::fs::write(&marker, "enabled\n").map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to write {}: {error}", marker.display()),
        )
    })?;
    std::fs::remove_file(&path).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to remove {}: {error}", path.display()),
        )
    })?;
    Ok(true)
}

fn restore_desktop_autostart() -> Result<bool, CliFailure> {
    let marker = mode::desktop_autostart_suspended_marker();
    if !marker.exists() {
        return Ok(false);
    }
    let Some(executable) = find_connected_desktop_executable() else {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "could not restore desktop autostart: connected-desktop was not found next to connected or on PATH",
        ));
    };
    write_desktop_autostart(&executable).map_err(|error| CliFailure::new(EXIT_FAILURE, error))?;
    std::fs::remove_file(&marker).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to remove {}: {error}", marker.display()),
        )
    })?;
    Ok(true)
}

fn spawn_self_detached() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("failed to resolve connected executable: {error}"))?;
    let mut command = std::process::Command::new(exe);
    command
        .env_remove(mode::ENV_MODE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("failed to launch Connected: {error}"))
}

fn run_default_entry() -> Result<(), CliFailure> {
    let effective = mode::detect_mode();
    if effective == AppMode::Desktop && mode::graphical_session_available() {
        let Some(desktop) = find_connected_desktop_executable() else {
            return Err(CliFailure::new(
                EXIT_FAILURE,
                "Connected Desktop is not installed in this package. Install the full Connected Linux package, or run `connected help` for CLI commands.",
            ));
        };
        use std::os::unix::process::CommandExt as _;
        let error = std::process::Command::new(desktop).exec();
        return Err(CliFailure::new(
            EXIT_FAILURE,
            format!("failed to start Connected Desktop: {error}"),
        ));
    }
    run_help(None)
}

async fn run_mode(
    action: ModeAction,
    config: Option<PathBuf>,
    socket: Option<PathBuf>,
    json: bool,
) -> Result<(), CliFailure> {
    let overrides = RuntimeOverrides {
        config,
        socket,
        ..RuntimeOverrides::default()
    };
    match action {
        ModeAction::Status => run_mode_status(json),
        ModeAction::Desktop { launch, no_launch } => {
            run_mode_desktop(!no_launch || launch, json, &overrides).await
        }
        ModeAction::Server => run_mode_server(json, &overrides).await,
    }
}

fn run_mode_status(json: bool) -> Result<(), CliFailure> {
    let effective = mode::detect_mode();
    let saved = mode::saved_mode();
    let graphical = mode::graphical_session_available();
    let env_override = std::env::var(mode::ENV_MODE)
        .ok()
        .and_then(|value| AppMode::parse(&value));
    let lock_path = mode::node_lock_path();
    let lock_held = mode::NodeLock::is_locked_at(&lock_path);
    let holder = lock_held.then(mode::node_lock_holder).flatten();
    let desktop_running = desktop_socket_alive();

    if json {
        print_json(&json!({
            "mode": effective.as_str(),
            "effective_mode": effective.as_str(),
            "saved_mode": saved.map(AppMode::as_str),
            "graphical_session": graphical,
            "environment_override": env_override.map(AppMode::as_str),
            "desktop_running": desktop_running,
            "node_lock_held": lock_held,
            "node_lock_holder": holder,
        }))?;
    } else {
        println!("Mode:            {}", effective.as_str());
        println!(
            "Saved preference: {}",
            saved.map(AppMode::as_str).unwrap_or("automatic")
        );
        println!(
            "Desktop session: {}",
            if graphical {
                "detected"
            } else {
                "not detected (Server/CLI mode)"
            }
        );
        println!(
            "Desktop app:     {}",
            if desktop_running {
                "running"
            } else {
                "not running"
            }
        );
        if lock_held {
            println!(
                "Node lock:       held{}",
                holder
                    .as_deref()
                    .map(|value| format!(" ({value})"))
                    .unwrap_or_default()
            );
        } else {
            println!("Node lock:       free");
        }
    }
    Ok(())
}

async fn run_mode_desktop(
    launch: bool,
    json: bool,
    overrides: &RuntimeOverrides,
) -> Result<(), CliFailure> {
    if !mode::graphical_session_available() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "No graphical desktop session was detected (DISPLAY and WAYLAND_DISPLAY are unset). This computer runs in Server/CLI mode; use `connected mode server` for the headless server.",
        ));
    }
    if launch && find_connected_desktop_executable().is_none() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "connected-desktop was not found next to connected or on PATH. Install the full Connected Linux package before switching to Desktop mode.",
        ));
    }

    let resolved = resolve_context(overrides).ok();
    let lock_path = resolved
        .as_ref()
        .map(|context| context.paths.lock_file.clone())
        .unwrap_or_else(mode::node_lock_path);

    let mut stopped = false;
    match systemctl_user_output(&["disable", "--now", SERVICE_NAME]) {
        Ok(output) if output.status.success() => stopped = true,
        Ok(_) => {
            if let Ok(output) = systemctl_user_output(&["stop", SERVICE_NAME])
                && output.status.success()
            {
                stopped = true;
            }
            let _ = systemctl_user_output(&["disable", SERVICE_NAME]);
        }
        Err(_) => {}
    }
    if let Some(context) = &resolved
        && transport::call(&context.paths.socket_path, Request::Shutdown)
            .await
            .is_ok()
    {
        stopped = true;
    }

    // If the currently running lock holder is the server daemon, stop it before
    // switching. A running Desktop process may hold the lock until we ask it to
    // quit below.
    if mode::NodeLock::is_locked_at(&lock_path) {
        let holder = mode::node_lock_holder_at(&lock_path);
        let held_by_desktop = desktop_socket_alive()
            && holder
                .as_deref()
                .is_some_and(|value| value.contains("mode=desktop"));
        if !held_by_desktop {
            let _ = wait_for_node_lock_free(&lock_path, Duration::from_secs(3)).await;
            if mode::NodeLock::is_locked_at(&lock_path) {
                return Err(CliFailure::new(
                    EXIT_REQUEST_FAILED,
                    "could not stop the Connected server. Run `connected stop`, then try `connected mode desktop` again.",
                ));
            }
        }
    }

    let mut warnings = Vec::new();
    let autostart_restored = match restore_desktop_autostart() {
        Ok(restored) => restored,
        Err(error) => {
            warnings.push(error.message);
            false
        }
    };
    mode::save_mode(AppMode::Desktop).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to save Desktop mode: {error}"),
        )
    })?;

    let desktop_was_running = desktop_socket_alive();
    if desktop_was_running {
        request_desktop_quit();
    }
    if !wait_for_desktop_exit(Duration::from_secs(8)).await {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "Connected Desktop did not exit in time; close it and run `connected mode desktop` again.",
        ));
    }
    if !wait_for_node_lock_free(&lock_path, Duration::from_secs(5)).await {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "the Connected server is still using the node lock; stop it with `connected stop` and try again.",
        ));
    }

    let mut launched = false;
    if launch {
        spawn_self_detached().map_err(|error| CliFailure::new(EXIT_FAILURE, error))?;
        launched = true;
    }

    if json {
        print_json(&json!({
            "mode": "desktop",
            "launched": launched,
            "autostart_restored": autostart_restored,
            "server_stopped": stopped,
            "warnings": warnings,
        }))?;
    } else {
        println!("Switched to Desktop mode.");
        if autostart_restored {
            println!("Desktop autostart restored.");
        }
        if launched {
            println!("Opening Connected Desktop…");
        } else {
            println!("Run `connected` when you want to open Connected Desktop.");
        }
        for warning in warnings {
            println!("Warning: {warning}");
        }
    }
    Ok(())
}

async fn rollback_mode_server(
    previous_saved: Option<AppMode>,
    suspended_autostart: bool,
    desktop_was_running: bool,
    overrides: &RuntimeOverrides,
) {
    if previous_saved == Some(AppMode::Server) {
        let _ = systemctl_user_output(&["start", SERVICE_NAME]);
    } else {
        // A failed Desktop -> Server switch must not leave a newly installed
        // enabled service behind to compete with Desktop at the next login.
        let _ = systemctl_user_output(&["disable", "--now", SERVICE_NAME]);
        let _ = systemctl_user_output(&["stop", SERVICE_NAME]);
    }
    if let Ok(context) = resolve_context(overrides)
        && transport::call(&context.paths.socket_path, Request::Shutdown)
            .await
            .is_ok()
    {
        let _ = wait_for_node_lock_free(&context.paths.lock_file, Duration::from_secs(3)).await;
    }
    match previous_saved {
        Some(previous) => {
            let _ = mode::save_mode(previous);
        }
        None => {
            let _ = mode::clear_saved_mode();
        }
    }
    if suspended_autostart {
        let _ = restore_desktop_autostart();
    }
    if desktop_was_running {
        let _ = spawn_self_detached();
    }
}

async fn run_mode_server(json: bool, overrides: &RuntimeOverrides) -> Result<(), CliFailure> {
    if find_connectedd_executable().is_none() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "connectedd was not found next to connected or on PATH. Install the full Connected Linux package before switching to Server mode.",
        ));
    }

    let previous_saved = mode::saved_mode();
    let desktop_was_running = desktop_socket_alive();
    if desktop_was_running {
        request_desktop_quit();
        if !wait_for_desktop_exit(Duration::from_secs(10)).await {
            return Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                "Connected Desktop did not exit; close it and try `connected mode server` again.",
            ));
        }
    } else {
        let daemon_lock_path = resolve_context(overrides)
            .map(|context| context.paths.lock_file)
            .unwrap_or_else(|_| mode::node_lock_path());
        let daemon_already_running = mode::NodeLock::is_locked_at(&daemon_lock_path)
            && mode::node_lock_holder_at(&daemon_lock_path)
                .as_deref()
                .is_some_and(|value| value.contains("mode=server"));
        if !daemon_already_running && !wait_for_desktop_exit(Duration::from_secs(2)).await {
            return Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                "another Connected node is still running; stop it before switching to Server mode.",
            ));
        }
    }

    // If a daemon is already running (manual or systemd), stop it cleanly
    // before setup restarts the managed service so two daemons never race for
    // the shared node lock.
    if let Ok(context) = resolve_context(overrides)
        && transport::call(&context.paths.socket_path, Request::Shutdown)
            .await
            .is_ok()
    {
        let _ = wait_for_node_lock_free(&context.paths.lock_file, Duration::from_secs(5)).await;
    }

    let suspended_autostart = match suspend_desktop_autostart() {
        Ok(suspended) => suspended,
        Err(error) => {
            if desktop_was_running {
                let _ = spawn_self_detached();
            }
            return Err(error);
        }
    };

    if let Err(error) = mode::save_mode(AppMode::Server) {
        if suspended_autostart {
            let _ = restore_desktop_autostart();
        }
        return Err(CliFailure::new(
            EXIT_FAILURE,
            format!("failed to save Server mode: {error}"),
        ));
    }

    let outcome = match perform_setup(
        overrides.config.clone(),
        overrides.socket.clone(),
        None,
        None,
        None,
        None,
        false,
        false,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            rollback_mode_server(
                previous_saved,
                suspended_autostart,
                desktop_was_running,
                overrides,
            )
            .await;
            return Err(error);
        }
    };

    if !outcome.ready {
        rollback_mode_server(
            previous_saved,
            suspended_autostart,
            desktop_was_running,
            overrides,
        )
        .await;
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "Server mode was configured but connectedd did not start; run `connected logs` to inspect the server, then `connected mode server` again.",
        ));
    }

    if json {
        let mut value = setup_json(&outcome);
        if let Some(object) = value.as_object_mut() {
            object.insert("mode".to_string(), json!("server"));
            object.insert(
                "desktop_autostart_suspended".to_string(),
                json!(suspended_autostart),
            );
        }
        print_json(&value)?;
    } else {
        println!("Switched to Server mode.");
        println!("Connected Desktop and Server keep separate identities, pairings, and history.");
        print_setup_human(&outcome);
    }
    Ok(())
}

fn client_context(overrides: RuntimeOverrides) -> Result<ClientContext, CliFailure> {
    let context = resolve_context(&overrides).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to resolve daemon configuration: {error:#}"),
        )
    })?;
    Ok(ClientContext {
        socket: context.paths.socket_path,
    })
}

struct ServiceSetupResult {
    ok: bool,
    unit_path: Option<PathBuf>,
    message: String,
}

fn systemd_quote(value: &Path) -> String {
    let value = value
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("\"{value}\"")
}

fn render_service_unit(
    executable: &Path,
    config_override: Option<&Path>,
    socket_override: Option<&Path>,
) -> String {
    let mut exec = systemd_quote(executable);
    if let Some(config) = config_override {
        exec.push_str(" \"--config\" ");
        exec.push_str(&systemd_quote(config));
    }
    if let Some(socket) = socket_override {
        exec.push_str(" \"--socket\" ");
        exec.push_str(&systemd_quote(socket));
    }
    format!(
        "[Unit]\nDescription=Connected Server & CLI\nDocumentation=https://github.com/paterkleomenis/connected\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={exec}\nRestart=on-failure\nRestartSec=3\nTimeoutStopSec=20\nNoNewPrivileges=true\nPrivateTmp=true\n\n[Install]\nWantedBy=default.target\n"
    )
}

fn find_connectedd_executable() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("connectedd");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("connectedd");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn install_user_service(
    config_override: Option<&Path>,
    socket_override: Option<&Path>,
) -> ServiceSetupResult {
    let Some(executable) = find_connectedd_executable() else {
        return ServiceSetupResult {
            ok: false,
            unit_path: None,
            message: "connectedd was not found next to connected or on PATH; start it manually"
                .to_string(),
        };
    };
    let unit_dir = dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("systemd")
        .join("user");
    let unit_path = unit_dir.join("connected-daemon.service");
    if let Err(error) = std::fs::create_dir_all(&unit_dir) {
        return ServiceSetupResult {
            ok: false,
            unit_path: Some(unit_path),
            message: format!("failed to create {}: {error}", unit_dir.display()),
        };
    }
    let unit = render_service_unit(&executable, config_override, socket_override);
    if let Err(error) = std::fs::write(&unit_path, unit) {
        return ServiceSetupResult {
            ok: false,
            unit_path: Some(unit_path),
            message: format!("failed to write {}: {error}", unit_dir.display()),
        };
    }

    let run_systemctl = |args: &[&str]| -> Result<String, String> {
        let output = std::process::Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .map_err(|error| format!("systemctl is unavailable: {error}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stderr).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
        }
    };

    for args in [
        &["daemon-reload"][..],
        &["enable", "connected-daemon"][..],
        &["restart", "connected-daemon"][..],
    ] {
        if let Err(error) = run_systemctl(args) {
            let detail = if error.is_empty() {
                "no error output".to_string()
            } else {
                error
            };
            return ServiceSetupResult {
                ok: false,
                unit_path: Some(unit_path),
                message: format!(
                    "wrote the user unit, but `systemctl --user {}` failed: {detail}",
                    args.join(" ")
                ),
            };
        }
    }
    ServiceSetupResult {
        ok: true,
        unit_path: Some(unit_path),
        message: "systemd user service enabled and started".to_string(),
    }
}

async fn daemon_ready(socket: &Path, wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if transport::call(socket, Request::Status).await.is_ok() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

fn toml_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn write_setup_config(
    path: &Path,
    name: &str,
    port: u16,
    inbox: &Path,
    share: &Path,
) -> Result<(), CliFailure> {
    let Some(parent) = path.parent() else {
        return Err(CliFailure::new(
            EXIT_FAILURE,
            "config path has no parent directory",
        ));
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to create {}: {error}", parent.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let content = format!(
        "# Generated by `connected setup`. Edit and restart the service if needed.\nname = {}\nport = {}\nbind = \"0.0.0.0\"\ninbox = {}\nlog_level = \"info\"\n\n[[shares]]\nid = \"share\"\nname = \"Shared Files\"\npath = {}\nmode = \"read_only\"\n",
        toml_quote(name),
        port,
        toml_quote(&inbox.to_string_lossy()),
        toml_quote(&share.to_string_lossy()),
    );
    let tmp = path.with_extension(format!("toml.tmp.{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to write {}: {error}", tmp.display()),
        )
    })?;
    file.write_all(content.as_bytes()).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to write {}: {error}", tmp.display()),
        )
    })?;
    let _ = file.sync_all();
    drop(file);
    std::fs::rename(&tmp, path).map_err(|error| {
        CliFailure::new(
            EXIT_FAILURE,
            format!("failed to replace {}: {error}", path.display()),
        )
    })?;
    Ok(())
}

struct SetupOutcome {
    created: bool,
    config: PathBuf,
    context: RuntimeContext,
    service: ServiceSetupResult,
    ready: bool,
    notice: Option<String>,
}

fn setup_share_summary(context: &RuntimeContext) -> Option<(String, PathBuf)> {
    context.config.shares.first().map(|share| {
        let path = if share.path.is_absolute() {
            share.path.clone()
        } else {
            context.paths.config_dir.join(&share.path)
        };
        (share.name.clone(), path)
    })
}

fn setup_json(outcome: &SetupOutcome) -> serde_json::Value {
    let share_summary = setup_share_summary(&outcome.context);
    json!({
        "created": outcome.created,
        "config": outcome.config,
        "name": outcome.context.config.resolved_name(),
        "role": "server",
        "inbox": outcome.context.paths.inbox,
        "share": share_summary.as_ref().map(|(name, path)| json!({"name": name, "path": path})),
        "service": {
            "ok": outcome.service.ok,
            "unit_path": outcome.service.unit_path,
            "message": outcome.service.message,
        },
        "daemon_ready": outcome.ready,
        "notice": outcome.notice,
    })
}

fn print_setup_human(outcome: &SetupOutcome) {
    println!("Connected Server setup");
    println!("  Name:    {}", outcome.context.config.resolved_name());
    println!("  Role:    server");
    println!("  Config:  {}", outcome.config.display());
    if let Some(notice) = &outcome.notice {
        println!("  Note:    {notice}");
    }
    println!("  Inbox:   {}", outcome.context.paths.inbox.display());
    if let Some((name, path)) = setup_share_summary(&outcome.context) {
        println!("  Share:   {name} (read-only) at {}", path.display());
    }
    if let Some(unit_path) = &outcome.service.unit_path {
        println!(
            "  Service: {} ({})",
            unit_path.display(),
            outcome.service.message
        );
    } else {
        println!("  Service: {}", outcome.service.message);
    }

    if outcome.ready {
        println!("\nDaemon is ready.");
        println!(
            "Pair a phone/computer from the Connected app, or run `connected pair` in another terminal."
        );
    } else {
        println!("\nDaemon is not running yet.");
        if outcome.service.ok {
            println!(
                "Check `systemctl --user status connected-daemon` and `journalctl --user -u connected-daemon -n 50`."
            );
        } else {
            println!("Start it manually in another terminal with: connectedd");
        }
    }
}

fn ensure_no_desktop_conflict() -> Result<(), CliFailure> {
    if mode::detect_mode() == AppMode::Desktop && desktop_socket_alive() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "Connected Desktop is running. Run `connected mode server` to switch to Server mode first.",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn perform_setup(
    config: Option<PathBuf>,
    socket: Option<PathBuf>,
    name: Option<String>,
    port: Option<u16>,
    inbox: Option<PathBuf>,
    share: Option<PathBuf>,
    no_service: bool,
    force: bool,
) -> Result<SetupOutcome, CliFailure> {
    let config_path = resolve_config_file(config.as_deref());
    let mut config_created = false;
    let mut notice = None;

    if config_path.exists() && !force {
        notice = Some(format!(
            "{} already exists; keeping it (use --force to replace it)",
            config_path.display()
        ));
    } else {
        let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let absolute = |path: PathBuf| {
            if path.is_absolute() {
                path
            } else {
                current_dir.join(path)
            }
        };
        let workspace = dirs::home_dir()
            .unwrap_or_else(|| current_dir.clone())
            .join("Connected");
        let inbox = inbox
            .map(absolute)
            .unwrap_or_else(|| workspace.join("Inbox"));
        let share = share
            .map(absolute)
            .unwrap_or_else(|| workspace.join("Share"));
        for directory in [&inbox, &share] {
            std::fs::create_dir_all(directory).map_err(|error| {
                CliFailure::new(
                    EXIT_FAILURE,
                    format!("failed to create {}: {error}", directory.display()),
                )
            })?;
        }
        let server_name = name.unwrap_or_else(crate::config::default_hostname);
        if server_name.trim().is_empty() {
            return Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                "server name must not be empty",
            ));
        }
        let port = port.unwrap_or(crate::config::DEFAULT_PORT);
        if port == 0 {
            return Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                "port must not be zero",
            ));
        }
        write_setup_config(&config_path, &server_name, port, &inbox, &share)?;
        config_created = true;
    }

    let overrides = RuntimeOverrides {
        config: Some(config_path.clone()),
        socket: socket.clone(),
        ..RuntimeOverrides::default()
    };
    let context = resolve_context(&overrides)
        .map_err(|error| CliFailure::new(EXIT_FAILURE, format!("{error:#}")))?;
    let resolved_socket = context.paths.socket_path.clone();

    let service = if no_service {
        ServiceSetupResult {
            ok: false,
            unit_path: None,
            message: "skipped (--no-service)".to_string(),
        }
    } else {
        ensure_no_desktop_conflict()?;
        install_user_service(config.as_deref(), socket.as_deref())
    };
    let ready = daemon_ready(&resolved_socket, Duration::from_secs(6)).await;
    if !no_service && ready && service.ok {
        let _ = mode::save_mode(AppMode::Server);
    }

    Ok(SetupOutcome {
        created: config_created,
        config: config_path,
        context,
        service,
        ready,
        notice,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_setup(
    config: Option<PathBuf>,
    socket: Option<PathBuf>,
    json: bool,
    yes: bool,
    name: Option<String>,
    port: Option<u16>,
    inbox: Option<PathBuf>,
    share: Option<PathBuf>,
    no_service: bool,
    force: bool,
    pair: bool,
) -> Result<(), CliFailure> {
    if json && pair {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "--pair is interactive and cannot be combined with --json",
        ));
    }
    let outcome = perform_setup(
        config.clone(),
        socket.clone(),
        name,
        port,
        inbox,
        share,
        no_service,
        force,
    )
    .await?;

    if json {
        print_json(&setup_json(&outcome))?;
        return Ok(());
    }

    print_setup_human(&outcome);

    if pair && !outcome.ready {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "cannot --pair because the daemon is not running",
        ));
    }
    if outcome.ready && (pair || (!yes && std::io::stdin().is_terminal())) {
        let listen_now = if pair {
            true
        } else {
            print!("\nListen for and approve a pairing now? [Y/n] ");
            let _ = std::io::stdout().flush();
            let answer = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line.trim().to_ascii_lowercase()
            })
            .await
            .unwrap_or_default();
            answer.is_empty() || answer == "y" || answer == "yes"
        };
        if listen_now {
            run_pair_listen(config, socket, false).await?;
        }
    }
    Ok(())
}

fn run_config(
    config: Option<PathBuf>,
    socket: Option<PathBuf>,
    json: bool,
    action: ConfigAction,
) -> Result<(), CliFailure> {
    match action {
        ConfigAction::Init { force } => {
            let path = resolve_config_file(config.as_deref());
            if path.exists() && !force {
                return Err(CliFailure::new(
                    EXIT_FAILURE,
                    format!(
                        "{} already exists; pass --force to overwrite it",
                        path.display()
                    ),
                ));
            }
            let Some(parent) = path.parent() else {
                return Err(CliFailure::new(
                    EXIT_FAILURE,
                    "configuration path has no parent directory",
                ));
            };
            std::fs::create_dir_all(parent).map_err(|error| {
                CliFailure::new(
                    EXIT_FAILURE,
                    format!("failed to create {}: {error}", parent.display()),
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&path).map_err(|error| {
                CliFailure::new(
                    EXIT_FAILURE,
                    format!("failed to write {}: {error}", path.display()),
                )
            })?;
            file.write_all(crate::config::example_config().as_bytes())
                .map_err(|error| {
                    CliFailure::new(
                        EXIT_FAILURE,
                        format!("failed to write {}: {error}", path.display()),
                    )
                })?;
            if json {
                print_json(&json!({ "created": true, "config": path }))?;
            } else {
                println!("Wrote example configuration to {}", path.display());
                println!(
                    "Edit it, then start the daemon with `systemctl --user start connected-daemon` or `connectedd`."
                );
            }
            Ok(())
        }
        ConfigAction::Check => {
            let context = resolve_context(&RuntimeOverrides {
                config: config.clone(),
                socket: socket.clone(),
                ..RuntimeOverrides::default()
            })
            .map_err(|error| CliFailure::new(EXIT_FAILURE, format!("{error:#}")))?;
            if json {
                print_json(&json!({
                    "ok": true,
                    "config": context.paths.config_file,
                    "config_exists": context.config_exists,
                    "inbox": context.paths.inbox,
                    "socket": context.paths.socket_path,
                    "data_dir": context.paths.data_dir,
                    "state_dir": context.paths.state_dir,
                }))?;
            } else {
                println!(
                    "configuration OK: {} (exists: {})",
                    context.paths.config_file.display(),
                    if context.config_exists {
                        "yes"
                    } else {
                        "no, using defaults"
                    }
                );
                println!("inbox: {}", context.paths.inbox.display());
                println!("socket: {}", context.paths.socket_path.display());
            }
            Ok(())
        }
    }
}

fn parse_address(value: &str) -> Result<SocketAddr, CliFailure> {
    value.parse::<SocketAddr>().map_err(|_| {
        CliFailure::new(
            EXIT_REQUEST_FAILED,
            format!("invalid address '{value}'; expected IP:PORT (for example 192.168.1.20:47999)"),
        )
    })
}

fn print_json<T: Serialize>(value: &T) -> Result<(), CliFailure> {
    let rendered = serde_json::to_string_pretty(value).map_err(|error| {
        CliFailure::new(EXIT_FAILURE, format!("failed to encode JSON: {error}"))
    })?;
    println!("{rendered}");
    Ok(())
}

fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    if rows.is_empty() {
        return;
    }
    let mut widths: Vec<usize> = headers.iter().map(|header| header.len()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if let Some(width) = widths.get_mut(index) {
                *width = (*width).max(cell.len());
            }
        }
    }
    let print_row = |cells: &[String]| {
        let mut line = String::new();
        for (index, width) in widths.iter().enumerate() {
            let cell = cells.get(index).map(String::as_str).unwrap_or("");
            if index + 1 == widths.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<width$}  "));
            }
        }
        println!("{}", line.trim_end());
    };
    print_row(
        &headers
            .iter()
            .map(|header| header.to_string())
            .collect::<Vec<_>>(),
    );
    print_row(
        &widths
            .iter()
            .map(|width| "-".repeat(*width))
            .collect::<Vec<_>>(),
    );
    for row in rows {
        print_row(row);
    }
}

fn short_id(id: &str, length: usize) -> String {
    if id.chars().count() <= length {
        id.to_string()
    } else {
        format!("{}…", id.chars().take(length).collect::<String>())
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn human_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

fn unexpected(response: Response) -> CliFailure {
    CliFailure::new(
        EXIT_DAEMON_UNAVAILABLE,
        format!("unexpected daemon response: {response:?}"),
    )
}

async fn run_status(
    json: bool,
    context: &ClientContext,
    device: Option<String>,
) -> Result<(), CliFailure> {
    if let Some(selector) = device {
        return match context.call(Request::RemoteStatus { selector }).await? {
            Response::RemoteStatus(status) => {
                if json {
                    print_json(&status)?;
                } else {
                    print_remote_status(&status);
                }
                Ok(())
            }
            other => Err(unexpected(other)),
        };
    }
    match context.call(Request::Status).await? {
        Response::Status(status) => {
            if json {
                print_json(&status)?;
            } else {
                print_status(&status);
            }
            Ok(())
        }
        other => Err(unexpected(other)),
    }
}

fn print_remote_status(status: &connected_core::ServerStatus) {
    println!("Server:     {} ({})", status.server_name, status.version);
    println!("Uptime:     {}", human_duration(status.uptime_secs));
    if let (Some(total), Some(available)) =
        (status.storage_total_bytes, status.storage_available_bytes)
    {
        println!(
            "Storage:    {} free of {}",
            human_bytes(available),
            human_bytes(total)
        );
    }
    println!(
        "Inbox:      {} file(s), {}",
        status.inbox_files,
        human_bytes(status.inbox_bytes)
    );
    println!(
        "Activity:   {} active transfer(s), {} trusted device(s)",
        status.active_transfers, status.trusted_devices
    );
    if status.shares.is_empty() {
        println!("Shares:     none visible (status.read without shares.read, or no shares)");
    } else {
        println!("Shares:");
        for share in &status.shares {
            println!(
                "  {}  {}  {}",
                share.name,
                share.mode.as_str(),
                if share.available {
                    "available"
                } else {
                    "unavailable"
                }
            );
        }
    }
    for warning in &status.warnings {
        println!("Warning:    {warning}");
    }
}

fn print_status(status: &StatusInfo) {
    println!(
        "Daemon:     connectedd {} (IPC protocol {}, uptime {})",
        status.version,
        status.protocol_version,
        human_duration(status.uptime_secs)
    );
    println!("Device:     {} ({})", status.local_name, status.device_id);
    println!(
        "Role:       {} ({})",
        status.role,
        if status.capabilities.is_empty() {
            "no advertised capabilities".to_string()
        } else {
            status.capabilities.join(", ")
        }
    );
    println!("Fingerprint: {}", status.fingerprint);
    println!(
        "Listening:  {} (UDP port {})",
        status.address.as_deref().unwrap_or("unknown"),
        status.port
    );
    println!("Inbox:      {}", status.inbox);
    println!(
        "Devices:    {} online, {} trusted",
        status.online_devices, status.trusted_devices
    );
    println!(
        "Transfers:  {} active, {} pairing request(s) pending",
        status.active_transfers, status.pending_pairing_requests
    );
}

async fn run_devices(json: bool, context: &ClientContext) -> Result<(), CliFailure> {
    match context.call(Request::ListDevices).await? {
        Response::Devices(devices) => {
            if json {
                print_json(&devices)?;
            } else if devices.is_empty() {
                println!("No devices discovered or trusted.");
            } else {
                print_devices(&devices);
            }
            Ok(())
        }
        other => Err(unexpected(other)),
    }
}

fn print_devices(devices: &[DeviceInfo]) {
    let rows: Vec<Vec<String>> = devices
        .iter()
        .map(|device| {
            let state = match (device.trusted, device.online) {
                (true, true) => "trusted, online",
                (true, false) => "trusted, offline",
                (false, true) => "available (not paired)",
                (false, false) => "unavailable",
            };
            vec![
                device.name.clone(),
                short_id(&device.id, 12),
                device.device_type.clone(),
                device.role.clone(),
                state.to_string(),
                device.address.clone().unwrap_or_else(|| "-".to_string()),
                device
                    .fingerprint
                    .as_deref()
                    .map(|fingerprint| short_id(fingerprint, 16))
                    .unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect();
    print_table(
        &[
            "NAME",
            "ID",
            "TYPE",
            "ROLE",
            "STATE",
            "ADDRESS",
            "FINGERPRINT",
        ],
        &rows,
    );
    if devices
        .iter()
        .any(|device| !device.trusted && device.online)
    {
        println!("\nPair an available device with `connected pair <name-or-id>`.");
    }
}

async fn run_pair(
    json: bool,
    context: &ClientContext,
    target: PairingTarget,
) -> Result<(), CliFailure> {
    let started = match context.call(Request::StartPairing { target }).await? {
        Response::PairingStarted(started) => started,
        other => return Err(unexpected(other)),
    };

    if !json {
        println!("Pairing target: {}", started.target);
        println!(
            "This device:    {} ({})",
            started.local_name, started.local_fingerprint
        );
        println!("Waiting for approval on the other device...");
        println!(
            "On the other device, list requests with `connected requests` and run `connected requests approve <fingerprint>`."
        );
    }

    let deadline = tokio::time::Instant::now() + PAIR_TIMEOUT;
    loop {
        let operation = match context
            .call(Request::GetPairingOperation {
                operation_id: started.operation_id.clone(),
            })
            .await?
        {
            Response::PairingOperation(Some(operation)) => operation,
            Response::PairingOperation(None) => {
                return Err(CliFailure::new(
                    EXIT_REQUEST_FAILED,
                    "pairing operation disappeared; the daemon may have restarted",
                ));
            }
            other => return Err(unexpected(other)),
        };

        if operation.state != PairingState::Pending {
            if json {
                print_json(&operation)?;
            } else {
                match operation.state {
                    PairingState::Approved => {
                        println!("Paired with {}.", operation.target);
                    }
                    PairingState::Rejected => {
                        println!("Pairing with {} was rejected.", operation.target);
                    }
                    PairingState::Failed => {
                        println!("Pairing with {} failed.", operation.target);
                    }
                    PairingState::Pending => unreachable!(),
                }
            }
            if operation.state == PairingState::Approved {
                return Ok(());
            }
            return Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                operation
                    .error
                    .unwrap_or_else(|| "pairing was not approved".to_string()),
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(CliFailure::new(
                EXIT_REQUEST_FAILED,
                format!(
                    "timed out waiting for pairing approval from {}",
                    started.target
                ),
            ));
        }
        tokio::time::sleep(PAIR_POLL_INTERVAL).await;
    }
}

async fn list_pairing_requests(
    context: &ClientContext,
) -> Result<Vec<PairingRequestInfo>, CliFailure> {
    match context.call(Request::ListPairingRequests).await? {
        Response::PairingRequests(requests) => Ok(requests),
        other => Err(unexpected(other)),
    }
}

fn resolve_request<'a>(
    requests: &'a [PairingRequestInfo],
    selector: &str,
) -> Result<&'a PairingRequestInfo, CliFailure> {
    if let Some(request) = requests
        .iter()
        .find(|request| request.fingerprint == selector)
    {
        return Ok(request);
    }
    let matches: Vec<_> = requests
        .iter()
        .filter(|request| request.fingerprint.starts_with(selector))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            format!("no pending pairing request matches fingerprint '{selector}'"),
        )),
        _ => Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            format!("fingerprint prefix '{selector}' is ambiguous; use a longer prefix"),
        )),
    }
}

async fn run_requests(
    json: bool,
    context: &ClientContext,
    action: RequestsAction,
) -> Result<(), CliFailure> {
    match action {
        RequestsAction::List => {
            let requests = list_pairing_requests(context).await?;
            if json {
                print_json(&requests)?;
            } else if requests.is_empty() {
                println!("No pending pairing requests.");
            } else {
                let now = crate::daemon::now_unix();
                let rows: Vec<Vec<String>> = requests
                    .iter()
                    .map(|request| {
                        vec![
                            request.device_name.clone(),
                            short_id(&request.device_id, 12),
                            request.fingerprint.clone(),
                            human_duration(request.expires_at.saturating_sub(now)),
                        ]
                    })
                    .collect();
                print_table(&["DEVICE", "DEVICE ID", "FINGERPRINT", "EXPIRES IN"], &rows);
                println!("\nApprove with `connected requests approve <fingerprint-or-prefix>`.");
            }
            Ok(())
        }
        RequestsAction::Approve { fingerprint } => {
            let requests = list_pairing_requests(context).await?;
            let request = resolve_request(&requests, &fingerprint)?.clone();
            match context
                .call(Request::ApprovePairing {
                    fingerprint: request.fingerprint.clone(),
                })
                .await?
            {
                Response::PairingApproved(approved) => {
                    if json {
                        print_json(&approved)?;
                    } else {
                        println!(
                            "Approved pairing with {} ({})",
                            approved.name,
                            short_id(&approved.fingerprint, 16)
                        );
                    }
                    Ok(())
                }
                other => Err(unexpected(other)),
            }
        }
        RequestsAction::Reject { fingerprint } => {
            let requests = list_pairing_requests(context).await?;
            let request = resolve_request(&requests, &fingerprint)?.clone();
            match context
                .call(Request::RejectPairing {
                    fingerprint: request.fingerprint.clone(),
                })
                .await?
            {
                Response::PairingRejected { fingerprint } => {
                    if json {
                        print_json(&json!({ "rejected": fingerprint }))?;
                    } else {
                        println!("Rejected pairing request {}.", short_id(&fingerprint, 16));
                    }
                    Ok(())
                }
                other => Err(unexpected(other)),
            }
        }
    }
}

async fn run_pair_listen(
    config: Option<PathBuf>,
    socket: Option<PathBuf>,
    json: bool,
) -> Result<(), CliFailure> {
    if json {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "--listen is interactive and cannot be combined with --json",
        ));
    }
    if !std::io::stdin().is_terminal() {
        return Err(CliFailure::new(
            EXIT_REQUEST_FAILED,
            "--listen requires an interactive terminal; use `connected requests approve <fingerprint>` in scripts",
        ));
    }

    let context = client_context(RuntimeOverrides {
        config,
        socket,
        ..RuntimeOverrides::default()
    })?;
    println!("Listening for pairing requests. Press Ctrl-C to stop.");
    let mut seen: HashSet<String> = HashSet::new();

    loop {
        let requests = list_pairing_requests(&context).await?;
        for request in requests {
            if !seen.insert(request.fingerprint.clone()) {
                continue;
            }
            println!(
                "\nPairing request from {} ({})",
                request.device_name,
                short_id(&request.device_id, 12)
            );
            println!("Fingerprint: {}", request.fingerprint);
            print!("Approve? [y]es / [n]o / [s]kip / [q]uit: ");
            std::io::stdout().flush().ok();

            let prompt = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                let read = std::io::stdin().read_line(&mut line);
                (read, line)
            })
            .await
            .map_err(|error| {
                CliFailure::new(EXIT_FAILURE, format!("failed to read prompt: {error}"))
            })?;
            let answer = match prompt {
                (Ok(_), line) => line.trim().to_ascii_lowercase(),
                (Err(error), _) => {
                    return Err(CliFailure::new(
                        EXIT_FAILURE,
                        format!("failed to read prompt: {error}"),
                    ));
                }
            };
            match answer.as_str() {
                "y" | "yes" => {
                    match context
                        .call(Request::ApprovePairing {
                            fingerprint: request.fingerprint.clone(),
                        })
                        .await
                    {
                        Ok(Response::PairingApproved(approved)) => {
                            println!(
                                "Approved {} ({}).",
                                approved.name,
                                short_id(&approved.fingerprint, 16)
                            );
                        }
                        Ok(other) => return Err(unexpected(other)),
                        Err(error) => println!("Approval failed: {}", error.message),
                    }
                }
                "n" | "no" => {
                    match context
                        .call(Request::RejectPairing {
                            fingerprint: request.fingerprint.clone(),
                        })
                        .await
                    {
                        Ok(_) => println!("Rejected {}.", request.device_name),
                        Err(error) => println!("Rejection failed: {}", error.message),
                    }
                }
                "q" | "quit" => return Ok(()),
                _ => println!("Skipped {}.", request.device_name),
            }
        }
        tokio::time::sleep(LISTEN_POLL_INTERVAL).await;
    }
}

async fn run_unpair(
    json: bool,
    context: &ClientContext,
    selector: String,
) -> Result<(), CliFailure> {
    match context.call(Request::Unpair { selector }).await? {
        Response::Unpaired {
            fingerprint,
            device_id,
            name,
        } => {
            if json {
                print_json(&json!({
                    "fingerprint": fingerprint,
                    "device_id": device_id,
                    "name": name,
                }))?;
            } else {
                println!("Unpaired {}.", name);
            }
            Ok(())
        }
        other => Err(unexpected(other)),
    }
}

fn print_grant_info(json: bool, info: &crate::ipc::GrantInfo) -> Result<(), CliFailure> {
    if json {
        print_json(info)?;
    } else {
        let grants = if info.grants.is_empty() {
            "none (file transfer implicit)".to_string()
        } else {
            info.grants.join(", ")
        };
        println!("{}: {}", info.name, grants);
    }
    Ok(())
}

async fn run_grants(
    json: bool,
    context: &ClientContext,
    action: GrantsAction,
) -> Result<(), CliFailure> {
    match action {
        GrantsAction::List => match context.call(Request::ListGrants).await? {
            Response::Grants(grants) => {
                if json {
                    print_json(&grants)?;
                } else if grants.is_empty() {
                    println!("No trusted devices.");
                } else {
                    let rows: Vec<Vec<String>> = grants
                        .iter()
                        .map(|grant| {
                            vec![
                                grant.name.clone(),
                                short_id(&grant.device_id, 12),
                                if grant.grants.is_empty() {
                                    "-".to_string()
                                } else {
                                    grant.grants.join(", ")
                                },
                            ]
                        })
                        .collect();
                    print_table(
                        &[
                            "DEVICE",
                            "DEVICE ID",
                            "OPTIONAL GRANTS (file transfer implicit)",
                        ],
                        &rows,
                    );
                    println!(
                        "\nSet with `connected grants set <device> status.read shares.read inbox.read`."
                    );
                }
                Ok(())
            }
            other => Err(unexpected(other)),
        },
        GrantsAction::Set {
            selector,
            capabilities,
        } => match context
            .call(Request::SetGrants {
                selector,
                capabilities,
            })
            .await?
        {
            Response::GrantsUpdated(info) => print_grant_info(json, &info),
            other => Err(unexpected(other)),
        },
    }
}

async fn run_send(
    json: bool,
    context: &ClientContext,
    selector: String,
    paths: Vec<PathBuf>,
    addr: Option<String>,
    detach: bool,
) -> Result<(), CliFailure> {
    let address = match addr {
        Some(addr) => Some(parse_address(&addr)?),
        None => None,
    };
    let transfers = match context
        .call(Request::StartSend {
            selector,
            address,
            paths,
        })
        .await?
    {
        Response::SendStarted { transfers } => transfers,
        other => return Err(unexpected(other)),
    };

    if detach {
        if json {
            print_json(&json!({ "transfers": transfers }))?;
        } else {
            for transfer in &transfers {
                println!("{} {}", transfer.id, transfer.filename);
            }
        }
        return Ok(());
    }

    follow_transfers(context, &transfers, json).await
}

#[derive(Clone)]
struct SeenTransfer {
    status: TransferStatus,
    transferred: u64,
    total: u64,
    last_percent_step: u64,
}

async fn follow_transfers(
    context: &ClientContext,
    initial: &[TransferInfo],
    json_output: bool,
) -> Result<(), CliFailure> {
    let ids: HashSet<String> = initial.iter().map(|transfer| transfer.id.clone()).collect();
    let mut seen: HashMap<String, SeenTransfer> = HashMap::new();

    for transfer in initial {
        emit_transfer_update(json_output, "transfer.started", transfer);
        seen.insert(
            transfer.id.clone(),
            SeenTransfer {
                status: transfer.status,
                transferred: transfer.bytes_transferred,
                total: transfer.bytes_total,
                last_percent_step: 0,
            },
        );
    }

    loop {
        let transfers = match context
            .call(Request::ListTransfers {
                active_only: false,
                limit: None,
                ids: Some(ids.iter().cloned().collect()),
            })
            .await?
        {
            Response::Transfers(transfers) => transfers,
            other => return Err(unexpected(other)),
        };
        let mut all_done = true;
        for transfer in transfers
            .iter()
            .filter(|transfer| ids.contains(&transfer.id))
        {
            let state = seen.entry(transfer.id.clone()).or_insert(SeenTransfer {
                status: TransferStatus::Active,
                transferred: 0,
                total: transfer.bytes_total,
                last_percent_step: 0,
            });
            let status_changed = state.status != transfer.status;
            let bytes_changed = state.transferred != transfer.bytes_transferred;

            if status_changed || bytes_changed {
                let event = match transfer.status {
                    TransferStatus::Active => {
                        if state.status == TransferStatus::Active {
                            "transfer.progress"
                        } else {
                            "transfer.started"
                        }
                    }
                    TransferStatus::Completed => "transfer.completed",
                    TransferStatus::Failed => "transfer.failed",
                    TransferStatus::Cancelled => "transfer.cancelled",
                    TransferStatus::Interrupted => "transfer.interrupted",
                };
                if json_output || status_changed {
                    emit_transfer_update(json_output, event, transfer);
                } else if let Some(percent) = transfer
                    .bytes_transferred
                    .saturating_mul(100)
                    .checked_div(transfer.bytes_total)
                {
                    let step = percent / 10;
                    if step > state.last_percent_step {
                        state.last_percent_step = step;
                        println!(
                            "{}: {percent}% ({} / {})",
                            transfer.filename,
                            human_bytes(transfer.bytes_transferred),
                            human_bytes(transfer.bytes_total)
                        );
                    }
                }
                state.status = transfer.status;
                state.transferred = transfer.bytes_transferred;
                state.total = transfer.bytes_total;
            }
            if !transfer.status.is_terminal() {
                all_done = false;
            }
        }

        let done_count = transfers
            .iter()
            .filter(|transfer| ids.contains(&transfer.id) && transfer.status.is_terminal())
            .count();
        if done_count == ids.len() {
            all_done = true;
        }
        if all_done && done_count == ids.len() {
            break;
        }
        tokio::time::sleep(SEND_POLL_INTERVAL).await;
    }

    let transfers = match context
        .call(Request::ListTransfers {
            active_only: false,
            limit: None,
            ids: Some(ids.iter().cloned().collect()),
        })
        .await?
    {
        Response::Transfers(transfers) => transfers,
        other => return Err(unexpected(other)),
    };
    let failed: Vec<_> = transfers
        .iter()
        .filter(|transfer| {
            ids.contains(&transfer.id) && transfer.status != TransferStatus::Completed
        })
        .collect();
    if failed.is_empty() {
        Ok(())
    } else {
        let details: Vec<String> = failed
            .iter()
            .map(|transfer| {
                format!(
                    "{} ({}){}",
                    transfer.filename,
                    transfer.id,
                    transfer
                        .error
                        .as_ref()
                        .map(|error| format!(": {error}"))
                        .unwrap_or_default()
                )
            })
            .collect();
        Err(CliFailure::new(
            EXIT_TRANSFER_FAILED,
            format!("transfer did not complete: {}", details.join("; ")),
        ))
    }
}

fn emit_transfer_update(json_output: bool, event: &str, transfer: &TransferInfo) {
    if json_output {
        let line = json!({
            "event": event,
            "transfer": transfer,
        });
        println!(
            "{}",
            serde_json::to_string(&line).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        match transfer.status {
            TransferStatus::Active => println!(
                "Sending {} ({} / {}) [{}]",
                transfer.filename,
                human_bytes(transfer.bytes_transferred),
                human_bytes(transfer.bytes_total),
                short_id(&transfer.id, 12)
            ),
            TransferStatus::Completed => println!(
                "Completed {} ({}) [{}]",
                transfer.filename,
                human_bytes(transfer.bytes_total),
                short_id(&transfer.id, 12)
            ),
            TransferStatus::Failed => println!(
                "Failed {}: {} [{}]",
                transfer.filename,
                transfer.error.as_deref().unwrap_or("unknown error"),
                short_id(&transfer.id, 12)
            ),
            TransferStatus::Cancelled => println!(
                "Cancelled {} [{}]",
                transfer.filename,
                short_id(&transfer.id, 12)
            ),
            TransferStatus::Interrupted => {
                println!(
                    "Interrupted {} [{}]",
                    transfer.filename,
                    short_id(&transfer.id, 12)
                )
            }
        }
    }
}

async fn run_transfers(
    json: bool,
    context: &ClientContext,
    active_only: bool,
    limit: Option<usize>,
) -> Result<(), CliFailure> {
    let transfers = match context
        .call(Request::ListTransfers {
            active_only,
            limit,
            ids: None,
        })
        .await?
    {
        Response::Transfers(transfers) => transfers,
        other => return Err(unexpected(other)),
    };
    if json {
        print_json(&transfers)?;
    } else if transfers.is_empty() {
        println!("No transfers found.");
    } else {
        print_transfers(&transfers);
    }
    Ok(())
}

fn status_label(status: TransferStatus) -> &'static str {
    match status {
        TransferStatus::Active => "active",
        TransferStatus::Completed => "completed",
        TransferStatus::Failed => "failed",
        TransferStatus::Cancelled => "cancelled",
        TransferStatus::Interrupted => "interrupted",
    }
}

fn print_transfers(transfers: &[TransferInfo]) {
    let rows: Vec<Vec<String>> = transfers
        .iter()
        .map(|transfer| {
            let direction = match transfer.direction {
                crate::ipc::TransferDirection::Incoming => "in",
                crate::ipc::TransferDirection::Outgoing => "out",
            };
            let progress = if transfer.status == TransferStatus::Active {
                if transfer.bytes_total > 0 {
                    format!(
                        "{} / {}",
                        human_bytes(transfer.bytes_transferred),
                        human_bytes(transfer.bytes_total)
                    )
                } else {
                    human_bytes(transfer.bytes_transferred)
                }
            } else {
                human_bytes(transfer.bytes_total)
            };
            let mut status = status_label(transfer.status).to_string();
            if let Some(error) = &transfer.error
                && transfer.status == TransferStatus::Failed
            {
                status.push_str(&format!(": {error}"));
            }
            vec![
                short_id(&transfer.id, 12),
                direction.to_string(),
                transfer.peer.clone(),
                transfer.filename.clone(),
                progress,
                status,
                crate::daemon::format_unix_time(
                    transfer.completed_at.unwrap_or(transfer.started_at),
                ),
            ]
        })
        .collect();
    print_table(
        &[
            "ID",
            "DIR",
            "PEER",
            "FILE",
            "SIZE/PROGRESS",
            "STATUS",
            "TIME",
        ],
        &rows,
    );
}

async fn run_cancel(
    json: bool,
    context: &ClientContext,
    transfer_id: String,
) -> Result<(), CliFailure> {
    match context
        .call(Request::CancelTransfer { transfer_id })
        .await?
    {
        Response::Cancelled { transfer_id } => {
            if json {
                print_json(&json!({ "cancelled": transfer_id }))?;
            } else {
                println!(
                    "Cancellation requested for transfer {}.",
                    short_id(&transfer_id, 12)
                );
            }
            Ok(())
        }
        other => Err(unexpected(other)),
    }
}

fn write_line_to<W: Write>(writer: &mut W, line: &str) -> Result<bool, CliFailure> {
    match writeln!(writer, "{line}") {
        Ok(()) => Ok(true),
        // `connected events | head` closes the pipe after a few lines. That
        // is normal shell usage, not a command failure.
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(CliFailure::new(
            EXIT_FAILURE,
            format!("failed to write to stdout: {error}"),
        )),
    }
}

fn write_stdout_line(line: &str) -> Result<bool, CliFailure> {
    let stdout = std::io::stdout();
    write_line_to(&mut stdout.lock(), line)
}

async fn run_events(json: bool, context: &ClientContext) -> Result<(), CliFailure> {
    let mut subscription = transport::subscribe_events(&context.socket)
        .await
        .map_err(CliFailure::from)?;
    if json {
        let ready = json!({
            "seq": 0,
            "event": "stream.ready",
            "data": { "protocol_version": crate::ipc::IPC_PROTOCOL_VERSION },
        });
        let line = serde_json::to_string(&ready).map_err(|error| {
            CliFailure::new(EXIT_FAILURE, format!("failed to encode event: {error}"))
        })?;
        if !write_stdout_line(&line)? {
            return Ok(());
        }
    } else {
        eprintln!("Subscribed to daemon events. Press Ctrl-C to stop.");
    }
    loop {
        match subscription.next().await {
            Ok(Some(envelope)) => {
                if json {
                    let line = serde_json::to_string(&envelope).map_err(|error| {
                        CliFailure::new(EXIT_FAILURE, format!("failed to encode event: {error}"))
                    })?;
                    if !write_stdout_line(&line)? {
                        return Ok(());
                    }
                } else if envelope.event == "events.lagged" {
                    eprintln!("warning: event stream lagged: {}", envelope.data);
                } else {
                    let line = format!(
                        "[{}] {} {}",
                        envelope.seq,
                        envelope.event,
                        serde_json::to_string(&envelope.data).unwrap_or_default()
                    );
                    if !write_stdout_line(&line)? {
                        return Ok(());
                    }
                }
            }
            Ok(None) => return Ok(()),
            Err(error) => return Err(CliFailure::from(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_unique_fingerprint_prefixes() {
        let request = PairingRequestInfo {
            fingerprint: "abcdef123456".to_string(),
            device_id: "device".to_string(),
            device_name: "Laptop".to_string(),
            received_at: 1,
            expires_at: 2,
        };
        let requests = vec![request];
        assert!(resolve_request(&requests, "abcd").is_ok());
        assert!(resolve_request(&requests, "zzzz").is_err());
    }

    #[test]
    fn human_bytes_rounds_to_readable_units() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
    }

    #[test]
    fn setup_service_unit_quotes_paths_and_passes_overrides() {
        let unit = render_service_unit(
            Path::new("/opt/My Server/connectedd"),
            Some(Path::new("/tmp/My Config/config.toml")),
            None,
        );
        assert!(unit.contains(
            "ExecStart=\"/opt/My Server/connectedd\" \"--config\" \"/tmp/My Config/config.toml\""
        ));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn broken_stdout_pipe_is_a_clean_stop_for_event_streams() {
        struct BrokenPipe;
        impl Write for BrokenPipe {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed pipe",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(!write_line_to(&mut BrokenPipe, "{\"event\":\"test\"}").unwrap());
    }
}
