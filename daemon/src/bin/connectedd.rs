#[cfg(target_os = "linux")]
use clap::Parser;

#[cfg(target_os = "linux")]
#[derive(Debug, Parser)]
#[command(name = "connectedd", version, about = "Headless Connected daemon")]
struct Args {
    /// Path to the daemon TOML configuration file.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
    /// Override the local CLI socket path.
    #[arg(long)]
    socket: Option<std::path::PathBuf>,
    /// Override the data directory (identity, core storage, default inbox).
    #[arg(long)]
    data_dir: Option<std::path::PathBuf>,
    /// Override the state directory (transfer history).
    #[arg(long)]
    state_dir: Option<std::path::PathBuf>,
    /// Override the runtime directory (socket and lock file).
    #[arg(long)]
    runtime_dir: Option<std::path::PathBuf>,
    /// Validate configuration and exit without starting the daemon.
    #[arg(long)]
    check_config: bool,
}

#[cfg(target_os = "linux")]
impl Args {
    fn into_daemon_args(self) -> connected_daemon::daemon::DaemonArgs {
        connected_daemon::daemon::DaemonArgs {
            config: self.config,
            socket: self.socket,
            data_dir: self.data_dir,
            state_dir: self.state_dir,
            runtime_dir: self.runtime_dir,
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::main(worker_threads = 4)]
async fn main() {
    let args = Args::parse();
    let check_config = args.check_config;
    let daemon_args = args.into_daemon_args();
    let context = match connected_daemon::paths::resolve_context(&daemon_args.overrides()) {
        Ok(context) => context,
        Err(error) => {
            eprintln!("connectedd: configuration error: {error:#}");
            std::process::exit(1);
        }
    };

    if check_config {
        println!(
            "configuration OK: {} (inbox: {})",
            context.paths.config_file.display(),
            context.paths.inbox.display()
        );
        return;
    }

    connected_daemon::daemon::init_tracing(&context.config.resolved_log_level());
    if let Err(error) = connected_daemon::daemon::run(daemon_args).await {
        tracing::error!("connectedd failed: {error:#}");
        eprintln!("connectedd: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("connectedd is only supported on Linux in this release");
    std::process::exit(1);
}
