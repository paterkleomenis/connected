#[cfg(target_os = "linux")]
#[tokio::main(worker_threads = 2)]
async fn main() {
    std::process::exit(connected_daemon::cli::main().await);
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("the Connected headless CLI is only supported on Linux in this release");
    std::process::exit(1);
}
