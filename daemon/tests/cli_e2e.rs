//! End-to-end tests driving the real `connectedd` and `connected` binaries.

#![cfg(target_os = "linux")]

use connected_core::{ConnectedClient, ConnectedEvent, DeviceCapability, DeviceRole, DeviceType};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const CONNECTEDD: &str = env!("CARGO_BIN_EXE_connectedd");
const CONNECTED: &str = env!("CARGO_BIN_EXE_connected");

fn free_port() -> u16 {
    UdpSocket::bind(("127.0.0.1", 0))
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn test_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "connected-daemon-e2e-{label}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&root).expect("create test root");
    root
}

fn clean_env(command: &mut Command) {
    for key in [
        "CONNECTED_DAEMON_CONFIG",
        "CONNECTED_DAEMON_SOCKET",
        "CONNECTED_DAEMON_DATA_DIR",
        "CONNECTED_DAEMON_STATE_DIR",
        "CONNECTED_DAEMON_RUNTIME_DIR",
        "CONNECTED_MODE",
        "CONNECTED_MODE_FILE",
        "CONNECTED_NODE_LOCK",
        "RUST_LOG",
    ] {
        command.env_remove(key);
    }
}

fn cli_command_for(spec: &DaemonPaths, args: &[&str]) -> Command {
    let mut command = Command::new(CONNECTED);
    clean_env(&mut command);
    command
        .arg("--config")
        .arg(&spec.config)
        .arg("--socket")
        .arg(&spec.socket)
        .args(args)
        .stdin(Stdio::null());
    command
}

#[derive(Debug)]
struct DaemonPaths {
    config: PathBuf,
    socket: PathBuf,
    data: PathBuf,
    state: PathBuf,
    runtime: PathBuf,
    inbox: PathBuf,
    log: PathBuf,
}

impl DaemonPaths {
    fn from_root(root: &Path) -> Self {
        Self {
            config: root.join("config.toml"),
            socket: root.join("connectedd.sock"),
            data: root.join("data"),
            state: root.join("state"),
            runtime: root.join("run"),
            inbox: root.join("inbox"),
            log: root.join("daemon.log"),
        }
    }
}

struct TestDaemon {
    name: String,
    port: u16,
    paths: DaemonPaths,
    extra_config: String,
    child: Option<Child>,
}

impl TestDaemon {
    fn new(root: &Path, name: &str, extra_config: &str) -> Self {
        let paths = DaemonPaths::from_root(root);
        std::fs::create_dir_all(&paths.inbox).expect("create inbox");
        Self {
            name: name.to_string(),
            port: free_port(),
            paths,
            extra_config: extra_config.to_string(),
            child: None,
        }
    }

    fn start(&mut self) {
        assert!(self.child.is_none(), "daemon already running");
        let history_line = if self.extra_config.contains("history_limit") {
            ""
        } else {
            "history_limit = 50\n"
        };
        let config = format!(
            "name = \"{}\"\nport = {}\nbind = \"127.0.0.1\"\ninbox = \"{}\"\n{}log_level = \"info\"\n{}",
            self.name,
            self.port,
            self.paths.inbox.display(),
            history_line,
            self.extra_config
        );
        std::fs::write(&self.paths.config, config).expect("write config");

        let log = File::create(&self.paths.log).expect("create daemon log");
        let stderr = log.try_clone().expect("clone log handle");
        let mut command = Command::new(CONNECTEDD);
        clean_env(&mut command);
        command.env(
            "CONNECTED_NODE_LOCK",
            self.paths.runtime.parent().unwrap().join("mode.lock"),
        );
        command
            .arg("--config")
            .arg(&self.paths.config)
            .arg("--socket")
            .arg(&self.paths.socket)
            .arg("--data-dir")
            .arg(&self.paths.data)
            .arg("--state-dir")
            .arg(&self.paths.state)
            .arg("--runtime-dir")
            .arg(&self.paths.runtime)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr));
        let child = command.spawn().expect("spawn connectedd");
        self.child = Some(child);
        self.wait_ready();
    }

    fn wait_ready(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(child) = self.child.as_mut()
                && let Some(status) = child.try_wait().expect("try_wait daemon")
            {
                panic!(
                    "daemon exited before becoming ready ({status}):\n{}",
                    self.log_contents()
                );
            }
            let output = self
                .cli_command(&["--json", "status"])
                .output()
                .expect("probe daemon status");
            if output.status.success() {
                return;
            }
            if Instant::now() >= deadline {
                panic!(
                    "daemon did not become ready:\nlast stderr: {}\nlog:\n{}",
                    String::from_utf8_lossy(&output.stderr),
                    self.log_contents()
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn log_contents(&self) -> String {
        std::fs::read_to_string(&self.paths.log).unwrap_or_default()
    }

    fn cli_command(&self, args: &[&str]) -> Command {
        cli_command_for(&self.paths, args)
    }

    fn cli_output(&self, args: &[&str]) -> Output {
        self.cli_command(args).output().expect("run connected CLI")
    }

    fn cli_json(&self, args: &[&str]) -> Value {
        let output = self.cli_output(args);
        assert!(
            output.status.success(),
            "CLI {:?} failed: stdout={} stderr={} log:\n{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            self.log_contents()
        );
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "CLI {:?} did not return JSON: {error}\nstdout: {}\nstderr: {}",
                args,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = self.cli_output(&["daemon", "stop"]);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child.try_wait().expect("try_wait daemon").is_some() {
                return;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("daemon did not stop in time:\n{}", self.log_contents());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn restart(&mut self) {
        assert!(self.child.is_none());
        self.start();
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_until<T, F>(timeout: Duration, mut probe: F) -> T
where
    F: FnMut() -> Option<T>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "condition timed out");
        thread::sleep(Duration::from_millis(100));
    }
}

fn wait_child_output(mut child: Child, timeout: Duration) -> Output {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait().expect("try_wait child").is_some() {
            return child.wait_with_output().expect("collect child output");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().expect("collect killed child");
            panic!(
                "CLI child timed out; stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn pairing_requests(daemon: &TestDaemon) -> Vec<Value> {
    daemon
        .cli_json(&["--json", "requests"])
        .as_array()
        .expect("requests array")
        .clone()
}

fn pair_initiate(initiator: &TestDaemon, receiver: &TestDaemon) -> (Child, Value) {
    let addr = format!("127.0.0.1:{}", receiver.port);
    let child = initiator
        .cli_command(&["--json", "pair", "--addr", &addr])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn initiating pair");
    let request = wait_until(Duration::from_secs(10), || {
        pairing_requests(receiver).into_iter().next()
    });
    (child, request)
}

fn pair_and_approve(initiator: &TestDaemon, receiver: &TestDaemon) -> Value {
    let (child, request) = pair_initiate(initiator, receiver);
    let fingerprint = request["fingerprint"].as_str().unwrap().to_string();
    let approved = receiver.cli_json(&["--json", "requests", "approve", &fingerprint]);
    assert_eq!(approved["name"], initiator.name);
    let output = wait_child_output(child, Duration::from_secs(45));
    assert!(
        output.status.success(),
        "pairing failed: stdout={} stderr={} receiver log:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        receiver.log_contents()
    );
    let operation: Value = serde_json::from_slice(&output.stdout).expect("pair JSON");
    assert_eq!(operation["state"], "approved");
    operation
}

fn find_device<'a>(devices: &'a Value, name: &str) -> &'a Value {
    devices
        .as_array()
        .expect("devices array")
        .iter()
        .find(|device| device["name"] == name)
        .unwrap_or_else(|| panic!("device {name} not found in {devices}"))
}

fn transfer_by_id<'a>(transfers: &'a Value, id: &str) -> Option<&'a Value> {
    transfers
        .as_array()?
        .iter()
        .find(|transfer| transfer["id"] == id)
}

fn raw_ipc(socket: &Path, writes: &[&[u8]]) -> String {
    let mut stream = UnixStream::connect(socket).expect("connect raw IPC socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    for write in writes {
        if stream.write_all(write).is_err() {
            break;
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
}

fn first_json_line(response: &str) -> Value {
    serde_json::from_str(
        response
            .lines()
            .next()
            .unwrap_or_else(|| panic!("expected a JSON response line, got {response:?}")),
    )
    .unwrap_or_else(|error| panic!("invalid JSON response {response:?}: {error}"))
}

#[test]
fn pair_send_hook_history_and_restart_preserve_identity() {
    let root = test_root("full-flow");
    let hook_out = root.join("hook-out");
    std::fs::create_dir_all(&hook_out).unwrap();
    let hook_script = root.join("hook.sh");
    let script = format!(
        "#!/bin/sh\nset -eu\nmkdir -p '{out}'\nprintf '%s\\n' \"$1\" > '{out}/arg_path'\nprintf '%s\\n' \"$2\" > '{out}/arg_peer'\nprintf '%s' \"$CONNECTED_PATH\" > '{out}/env_path'\ncat > '{out}/stdin.json'\n",
        out = hook_out.display()
    );
    std::fs::write(&hook_script, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let hooks = format!(
        "[[hooks]]\nevent = \"transfer.received\"\ncommand = [\"{}\", \"{{path}}\", \"{{peer}}\"]\ntimeout_secs = 10\n",
        hook_script.display()
    );
    let mut a = TestDaemon::new(&root.join("a"), "Daemon A", "");
    let mut b = TestDaemon::new(&root.join("b"), "Daemon B", &hooks);
    a.start();
    b.start();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&b.paths.socket)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&b.paths.runtime)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    let status_before = b.cli_json(&["--json", "status"]);
    let device_id_before = status_before["device_id"].as_str().unwrap().to_string();
    let fingerprint_before = status_before["fingerprint"].as_str().unwrap().to_string();

    let operation = pair_and_approve(&a, &b);
    assert_eq!(operation["state"], "approved");

    let devices_a = a.cli_json(&["--json", "devices"]);
    let device_b = find_device(&devices_a, "Daemon B");
    assert_eq!(device_b["trusted"], true);
    assert_eq!(device_b["name"], "Daemon B");
    let devices_b = b.cli_json(&["--json", "devices"]);
    let device_a = find_device(&devices_b, "Daemon A");
    assert_eq!(device_a["trusted"], true);

    // Remote server status through the CLI (A fetches authenticated status from B).
    let remote_status = a.cli_json(&["--json", "status", "Daemon B"]);
    assert_eq!(remote_status["server_name"], "Daemon B");
    assert!(remote_status["inbox_files"].is_u64());
    assert!(remote_status["storage_total_bytes"].is_u64());

    let source = root.join("report with spaces;$(x).txt");
    let payload = b"headless transfer payload\n";
    std::fs::write(&source, payload).unwrap();

    let output = a.cli_output(&["--json", "send", "Daemon B", source.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "send failed: stdout={} stderr={} logs: A={} B={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        a.log_contents(),
        b.log_contents()
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("send NDJSON line"))
        .collect();
    let last = lines.last().expect("send events");
    assert_eq!(last["event"], "transfer.completed");
    assert_eq!(last["transfer"]["status"], "completed");
    let outgoing_id = last["transfer"]["id"].as_str().unwrap();

    let received_path = b.paths.inbox.join("report with spaces;$(x).txt");
    assert_eq!(std::fs::read(&received_path).unwrap(), payload);

    let incoming = wait_until(Duration::from_secs(10), || {
        let transfers = b.cli_json(&["--json", "transfers"]);
        let transfer = transfers
            .as_array()?
            .iter()
            .find(|transfer| transfer["direction"] == "incoming")
            .cloned()?;
        (transfer["status"] == "completed").then_some(transfer)
    });
    assert_eq!(incoming["peer"], "Daemon A");
    assert_eq!(incoming["filename"], "report with spaces;$(x).txt");
    assert_eq!(
        incoming["destination_path"],
        received_path.display().to_string()
    );
    assert_eq!(incoming["bytes_total"], payload.len() as u64);

    let completed_outgoing = wait_until(Duration::from_secs(10), || {
        let transfers = a.cli_json(&["--json", "transfers"]);
        let transfer = transfer_by_id(&transfers, outgoing_id)?;
        (transfer["status"] == "completed").then_some(transfer.clone())
    });
    assert_eq!(completed_outgoing["peer"], "Daemon B");
    assert_eq!(
        completed_outgoing["source_path"],
        source.display().to_string()
    );

    // Hook receives the final (safe) path as a literal argv value, fixed env,
    // and structured JSON on stdin. Shell metacharacters must not be interpreted.
    let wait_for_hook_file = |name: &str| {
        wait_until(Duration::from_secs(10), || {
            let value = std::fs::read_to_string(hook_out.join(name)).ok()?;
            (!value.is_empty()).then_some(value)
        })
    };
    let arg_path = wait_for_hook_file("arg_path");
    assert_eq!(arg_path.trim(), received_path.display().to_string());
    assert_eq!(wait_for_hook_file("arg_peer").trim(), "Daemon A");
    assert_eq!(
        wait_for_hook_file("env_path"),
        received_path.display().to_string()
    );
    let hook_json: Value =
        serde_json::from_str(&wait_for_hook_file("stdin.json")).expect("hook stdin JSON");
    assert_eq!(hook_json["event"], "transfer.received");
    assert_eq!(
        hook_json["transfer"]["filename"],
        "report with spaces;$(x).txt"
    );
    assert_eq!(
        hook_json["transfer"]["destination_path"],
        received_path.display().to_string()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(b.paths.state.join("history.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // Directories are sent recursively by core through the same pinned path.
    let folder = root.join("album");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("song.txt"), b"nested directory payload").unwrap();
    let folder_output = a.cli_output(&["--json", "send", "Daemon B", folder.to_str().unwrap()]);
    assert!(
        folder_output.status.success(),
        "folder send failed: stdout={} stderr={} logs: A={} B={}",
        String::from_utf8_lossy(&folder_output.stdout),
        String::from_utf8_lossy(&folder_output.stderr),
        a.log_contents(),
        b.log_contents()
    );
    assert_eq!(
        std::fs::read(b.paths.inbox.join("album").join("song.txt")).unwrap(),
        b"nested directory payload"
    );

    // Graceful restart preserves identity, trust, and transfer history.
    b.stop();
    assert!(
        !b.paths.socket.exists(),
        "graceful shutdown must remove socket"
    );
    b.restart();
    let status_after = b.cli_json(&["--json", "status"]);
    assert_eq!(status_after["device_id"], device_id_before);
    assert_eq!(status_after["fingerprint"], fingerprint_before);
    let history_after = b.cli_json(&["--json", "transfers"]);
    let restored = history_after
        .as_array()
        .unwrap()
        .iter()
        .find(|transfer| transfer["filename"] == "report with spaces;$(x).txt")
        .expect("completed incoming transfer should survive restart");
    assert_eq!(restored["status"], "completed");
    let devices_after = b.cli_json(&["--json", "devices"]);
    assert_eq!(find_device(&devices_after, "Daemon A")["trusted"], true);

    let unpaired = b.cli_json(&["--json", "unpair", "Daemon A"]);
    assert_eq!(unpaired["name"], "Daemon A");
    let devices_without_a = b.cli_json(&["--json", "devices"]);
    assert!(
        !devices_without_a
            .as_array()
            .unwrap()
            .iter()
            .any(|device| device["name"] == "Daemon A" && device["trusted"] == true),
        "unpaired device must no longer be trusted: {devices_without_a}"
    );

    a.stop();
    b.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pairing_rejection_leaves_no_trust_and_cancel_stops_transfer() {
    let root = test_root("reject-cancel");
    let mut a = TestDaemon::new(&root.join("a"), "Daemon A", "");
    let mut b = TestDaemon::new(&root.join("b"), "Daemon B", "");
    a.start();
    b.start();

    // Subscribe to live daemon events before triggering the pairing request.
    let mut events_child = b
        .cli_command(&["--json", "events"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn connected events");
    let stdout = events_child.stdout.take().expect("events stdout");
    let (event_tx, event_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if event_tx.send(line).is_err() {
                break;
            }
        }
    });
    let ready: Value = serde_json::from_str(
        &event_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("events stream should announce readiness"),
    )
    .expect("ready JSON");
    assert_eq!(ready["event"], "stream.ready");

    // Reject path.
    let (child, request) = pair_initiate(&a, &b);
    let fingerprint = request["fingerprint"].as_str().unwrap().to_string();
    let requested_event = wait_until(Duration::from_secs(10), || {
        let line = event_rx.recv_timeout(Duration::from_secs(5)).ok()?;
        let event: Value = serde_json::from_str(&line).ok()?;
        (event["event"] == "pairing.requested").then_some(event)
    });
    assert_eq!(requested_event["data"]["fingerprint"], fingerprint.as_str());
    assert_eq!(requested_event["data"]["device_name"], "Daemon A");

    let rejected = b.cli_json(&["--json", "requests", "reject", &fingerprint]);
    assert_eq!(rejected["rejected"], fingerprint);
    let output = wait_child_output(child, Duration::from_secs(45));
    assert!(
        !output.status.success(),
        "rejected pairing must fail the initiating CLI"
    );
    let _ = events_child.kill();
    let _ = events_child.wait();
    assert!(pairing_requests(&b).is_empty());
    for daemon in [&a, &b] {
        let devices = daemon.cli_json(&["--json", "devices"]);
        let any_trusted = devices
            .as_array()
            .unwrap()
            .iter()
            .any(|device| device["trusted"] == true);
        assert!(!any_trusted, "rejected pairing must not create trust");
    }

    // Rejection leaves an unpaired record, so a fresh request can be approved.
    let operation = pair_and_approve(&a, &b);
    assert_eq!(operation["state"], "approved");

    // Cancel a sufficiently large transfer immediately after it starts.
    let large = root.join("large.bin");
    let file = File::create(&large).unwrap();
    file.set_len(512 * 1024 * 1024).unwrap();
    file.sync_all().unwrap();

    let output = a.cli_output(&[
        "--json",
        "send",
        "--detach",
        "Daemon B",
        large.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "detached send failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let started: Value = serde_json::from_slice(&output.stdout).expect("detach JSON");
    let id = started["transfers"][0]["id"].as_str().unwrap().to_string();

    let cancel = a.cli_output(&["--json", "cancel", &id]);
    assert!(
        cancel.status.success(),
        "cancel failed: {} {}",
        String::from_utf8_lossy(&cancel.stdout),
        String::from_utf8_lossy(&cancel.stderr)
    );
    let transfer = wait_until(Duration::from_secs(15), || {
        let transfers = a.cli_json(&["--json", "transfers"]);
        let transfer = transfer_by_id(&transfers, &id)?.clone();
        (transfer["status"] != "active").then_some(transfer)
    });
    assert_eq!(transfer["status"], "cancelled", "transfer: {transfer}");

    a.stop();
    b.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn multi_file_send_completes_and_history_limit_is_enforced() {
    let root = test_root("multi-history");
    let mut a = TestDaemon::new(&root.join("a"), "Daemon A", "");
    let mut b = TestDaemon::new(&root.join("b"), "Daemon B", "history_limit = 3\n");
    a.start();
    b.start();
    let operation = pair_and_approve(&a, &b);
    assert_eq!(operation["state"], "approved");

    let mut paths = Vec::new();
    for index in 0..5 {
        let path = root.join(format!("file-{index}.txt"));
        std::fs::write(&path, format!("payload-{index}")).unwrap();
        paths.push(path);
    }

    let mut args = vec!["--json", "send", "--detach", "Daemon B"];
    let path_strings: Vec<String> = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    args.extend(path_strings.iter().map(String::as_str));
    let output = a.cli_output(&args);
    assert!(
        output.status.success(),
        "multi-send failed: stdout={} stderr={} logs: A={} B={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        a.log_contents(),
        b.log_contents()
    );
    let started: Value = serde_json::from_slice(&output.stdout).expect("detach JSON");
    let transfers = started["transfers"].as_array().expect("transfers array");
    assert_eq!(
        transfers.len(),
        5,
        "each top-level path is tracked separately"
    );
    let ids: Vec<String> = transfers
        .iter()
        .map(|transfer| transfer["id"].as_str().unwrap().to_string())
        .collect();

    for (index, path) in paths.iter().enumerate() {
        let received = b
            .paths
            .inbox
            .join(path.file_name().unwrap().to_string_lossy().as_ref());
        wait_until(Duration::from_secs(15), || {
            (std::fs::read(&received).ok().as_deref()
                == Some(format!("payload-{index}").as_bytes()))
            .then_some(())
        });
    }

    // All sender transfers complete, and the receiver retains only the
    // configured three newest terminal records.
    wait_until(Duration::from_secs(15), || {
        let all = a.cli_json(&["--json", "transfers"]);
        let all_completed = ids
            .iter()
            .all(|id| transfer_by_id(&all, id).is_some_and(|t| t["status"] == "completed"));
        let b_transfers = b.cli_json(&["--json", "transfers"]);
        let b_records = b_transfers.as_array().unwrap();
        (all_completed
            && b_records.len() == 3
            && b_records.iter().all(|t| t["status"] == "completed"))
        .then_some(())
    });

    a.stop();
    b.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn port_fallback_logs_guidance_when_another_instance_holds_the_port() {
    let root = test_root("port-fallback");
    let mut daemon = TestDaemon::new(&root.join("daemon"), "Fallback Daemon", "");
    let blocker = UdpSocket::bind(("127.0.0.1", daemon.port))
        .expect("occupy the daemon's configured UDP port");
    daemon.start();

    let status = daemon.cli_json(&["--json", "status"]);
    assert_ne!(
        status["port"].as_u64().unwrap(),
        daemon.port as u64,
        "daemon should fall back to a free UDP port"
    );
    let log = daemon.log_contents();
    assert!(log.contains("configured UDP port"), "{log}");
    assert!(log.contains("Connected Desktop"), "{log}");
    assert!(log.contains("independent nodes"), "{log}");

    drop(blocker);
    daemon.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mode_status_detects_desktop_headless_and_saved_preference() {
    let root = test_root("mode-status");
    let mode_file = root.join("mode");
    let runtime_dir = root.join("run");
    std::fs::create_dir_all(&runtime_dir).unwrap();
    std::fs::write(runtime_dir.join("wayland-test"), b"").unwrap();

    let run = |graphical: bool, args: &[&str]| {
        let mut command = Command::new(CONNECTED);
        clean_env(&mut command);
        command.env("CONNECTED_MODE_FILE", &mode_file);
        command.env("CONNECTED_NODE_LOCK", root.join("node.lock"));
        command.env("XDG_RUNTIME_DIR", &runtime_dir);
        if graphical {
            command.env("WAYLAND_DISPLAY", "wayland-test");
            command.env("DISPLAY", "");
        } else {
            command.env("DISPLAY", "");
            command.env("WAYLAND_DISPLAY", "");
        }
        command.args(args).output().expect("run connected mode")
    };

    let headless = run(false, &["--json", "mode"]);
    assert!(headless.status.success(), "{headless:?}");
    let headless_json: Value = serde_json::from_slice(&headless.stdout).expect("mode JSON");
    assert_eq!(headless_json["mode"], "server");
    assert_eq!(headless_json["graphical_session"], false);
    assert!(headless_json["saved_mode"].is_null());

    std::fs::write(&mode_file, "desktop\n").unwrap();
    let still_headless = run(false, &["--json", "mode"]);
    let still_headless_json: Value =
        serde_json::from_slice(&still_headless.stdout).expect("mode JSON");
    assert_eq!(still_headless_json["mode"], "server");
    assert_eq!(still_headless_json["saved_mode"], "desktop");

    let graphical = run(true, &["--json", "mode"]);
    let graphical_json: Value = serde_json::from_slice(&graphical.stdout).expect("mode JSON");
    assert_eq!(graphical_json["mode"], "desktop");
    assert_eq!(graphical_json["graphical_session"], true);

    let env_override = Command::new(CONNECTED)
        .env("CONNECTED_MODE_FILE", &mode_file)
        .env("CONNECTED_NODE_LOCK", root.join("node.lock"))
        .env("CONNECTED_MODE", "server")
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env("DISPLAY", "")
        .args(["--json", "mode"])
        .output()
        .expect("run connected mode override");
    assert!(env_override.status.success());
    let override_json: Value = serde_json::from_slice(&env_override.stdout).unwrap();
    assert_eq!(override_json["mode"], "server");
    assert_eq!(override_json["environment_override"], "server");

    let mut no_args = Command::new(CONNECTED);
    clean_env(&mut no_args);
    no_args
        .env("CONNECTED_MODE_FILE", &mode_file)
        .env("CONNECTED_NODE_LOCK", root.join("node.lock"))
        .env("DISPLAY", "")
        .env("WAYLAND_DISPLAY", "");
    let output = no_args.output().expect("run connected without args");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Connected — private file transfer"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn setup_accepts_name_as_positional_or_option_and_rejects_both() {
    let root = test_root("setup-name");
    let config = root.join("server.toml");
    let run = |args: &[&str]| {
        let mut command = Command::new(CONNECTED);
        clean_env(&mut command);
        command
            .arg("--config")
            .arg(&config)
            .arg("--socket")
            .arg(root.join("setup.sock"))
            .args(["--json", "setup", "--yes", "--no-service"])
            .args(args)
            .output()
            .expect("run setup name test")
    };

    let positional = run(&[
        "Positional Server",
        "--inbox",
        root.join("Inbox1").to_str().unwrap(),
        "--share",
        root.join("Share1").to_str().unwrap(),
    ]);
    assert!(positional.status.success(), "{positional:?}");
    let value: Value = serde_json::from_slice(&positional.stdout).unwrap();
    assert_eq!(value["name"], "Positional Server");

    let conflict = run(&[
        "Positional Again",
        "--name",
        "Flag Name",
        "--inbox",
        root.join("Inbox2").to_str().unwrap(),
        "--share",
        root.join("Share2").to_str().unwrap(),
        "--force",
    ]);
    assert!(!conflict.status.success());
    assert_eq!(conflict.status.code(), Some(2));

    let flag = run(&[
        "--name",
        "Flag Server",
        "--inbox",
        root.join("Inbox3").to_str().unwrap(),
        "--share",
        root.join("Share3").to_str().unwrap(),
        "--force",
    ]);
    assert!(flag.status.success(), "{flag:?}");
    let value: Value = serde_json::from_slice(&flag.stdout).unwrap();
    assert_eq!(value["name"], "Flag Server");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn one_command_setup_creates_ready_server_workspace() {
    let root = test_root("setup-command");
    let config = root.join("server.toml");
    let socket = root.join("daemon.sock");
    let inbox = root.join("Inbox");
    let share = root.join("Share");
    let port = free_port();

    let run_setup = |extra: &[&str]| {
        let mut command = Command::new(CONNECTED);
        clean_env(&mut command);
        command
            .arg("--config")
            .arg(&config)
            .arg("--socket")
            .arg(&socket)
            .args(["--json", "setup", "--yes", "--no-service"])
            .args(extra)
            .output()
            .expect("run connected setup")
    };

    let port_string = port.to_string();
    let output = run_setup(&[
        "Easy Server",
        "--inbox",
        inbox.to_str().unwrap(),
        "--share",
        share.to_str().unwrap(),
        "--port",
        &port_string,
    ]);
    assert!(
        output.status.success(),
        "setup failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: Value = serde_json::from_slice(&output.stdout).expect("setup JSON");
    assert_eq!(summary["created"], true);
    assert_eq!(summary["name"], "Easy Server");
    assert_eq!(summary["role"], "server");
    assert_eq!(summary["inbox"], inbox.display().to_string());
    assert_eq!(summary["share"]["name"], "Shared Files");
    assert_eq!(summary["service"]["ok"], false);
    assert_eq!(summary["daemon_ready"], false);
    assert!(config.is_file());
    assert!(inbox.is_dir());
    assert!(share.is_dir());

    // A second run without --force keeps the existing config and reports it.
    let second: Value = serde_json::from_slice(&run_setup(&[]).stdout).expect("second setup JSON");
    assert_eq!(second["created"], false);
    assert!(
        second["notice"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );

    // The generated config starts the daemon with no manual editing.
    let log_path = root.join("daemon.log");
    let log = File::create(&log_path).unwrap();
    let stderr = log.try_clone().unwrap();
    let mut command = Command::new(CONNECTEDD);
    clean_env(&mut command);
    command.env("CONNECTED_NODE_LOCK", root.join("mode.lock"));
    command
        .arg("--config")
        .arg(&config)
        .arg("--socket")
        .arg(&socket)
        .arg("--data-dir")
        .arg(root.join("data"))
        .arg("--state-dir")
        .arg(root.join("state"))
        .arg("--runtime-dir")
        .arg(root.join("run"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr));
    let mut daemon = command.spawn().expect("spawn daemon from setup config");

    let status = wait_until(Duration::from_secs(15), || {
        let mut probe = Command::new(CONNECTED);
        clean_env(&mut probe);
        let output = probe
            .arg("--config")
            .arg(&config)
            .arg("--socket")
            .arg(&socket)
            .args(["--json", "status"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice::<Value>(&output.stdout).ok()
    });
    assert_eq!(status["role"], "server");
    assert_eq!(status["port"], port);
    let caps: Vec<&str> = status["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(caps.contains(&"shares.read"));
    assert!(caps.contains(&"status.read"));

    let mut stop = Command::new(CONNECTED);
    clean_env(&mut stop);
    let _ = stop
        .arg("--config")
        .arg(&config)
        .arg("--socket")
        .arg(&socket)
        .arg("stop")
        .output();
    wait_until(Duration::from_secs(15), || {
        daemon.try_wait().ok().flatten().map(|_| ())
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_rpc_grants_and_read_only_shares_are_enforced() {
    let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let root = test_root("server-rpc");
    let share_dir = root.join("photos");
    std::fs::create_dir_all(&share_dir).unwrap();
    std::fs::write(share_dir.join("hello.txt"), b"hello from share").unwrap();
    let extra = format!(
        "[[shares]]\nid = \"photos\"\nname = \"Photos\"\npath = \"{}\"\nmode = \"read_only\"\n",
        share_dir.display()
    );
    let mut server = TestDaemon::new(&root.join("server"), "Server B", &extra);
    server.start();

    let local_status = server.cli_json(&["--json", "status"]);
    assert_eq!(local_status["role"], "server");
    let caps: Vec<&str> = local_status["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(caps.contains(&"files.send"));
    assert!(caps.contains(&"files.receive"));
    assert!(caps.contains(&"status.read"));
    assert!(caps.contains(&"shares.read"));

    let tester = ConnectedClient::new_with_ip(
        "Tester".to_string(),
        DeviceType::Unknown,
        free_port(),
        localhost,
        Some(root.join("tester").join("storage")),
    )
    .await
    .expect("tester client init");

    // Pair the raw core client with the server daemon.
    let target_port = server.port;
    let handshake_client = tester.clone();
    let handshake = tokio::spawn(async move {
        handshake_client
            .send_handshake(localhost, target_port)
            .await
    });
    let request = wait_until(Duration::from_secs(10), || {
        pairing_requests(&server).into_iter().next()
    });
    let fingerprint = request["fingerprint"].as_str().unwrap().to_string();
    server.cli_json(&["--json", "requests", "approve", &fingerprint]);
    handshake
        .await
        .expect("handshake task")
        .expect("handshake should complete");
    let server_id = server.cli_json(&["--json", "status"])["device_id"]
        .as_str()
        .unwrap()
        .to_string();

    let default_grants = server.cli_json(&["--json", "grants"]);
    let tester_grant = default_grants
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["name"] == "Tester")
        .expect("tester grant row");
    assert!(
        tester_grant["grants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|grant| grant == "status.read")
    );
    assert!(
        tester_grant["grants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|grant| grant == "shares.read")
    );
    assert!(
        !tester_grant["grants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|grant| grant == "inbox.read")
    );

    let info = tester
        .fetch_node_info_for_device(&server_id, localhost, server.port)
        .await
        .expect("node info RPC");
    assert_eq!(info.role, DeviceRole::Server);
    assert!(info.capabilities.contains(DeviceCapability::SharesRead));
    assert!(info.granted.contains(DeviceCapability::StatusRead));
    assert!(info.granted.contains(DeviceCapability::SharesRead));
    assert!(!info.granted.contains(DeviceCapability::InboxRead));

    let status = tester
        .fetch_server_status_for_device(&server_id, localhost, server.port)
        .await
        .expect("server status RPC");
    assert_eq!(status.server_name, "Server B");
    assert_eq!(status.shares.len(), 1);
    assert_eq!(status.shares[0].id, "photos");
    assert!(status.storage_total_bytes.is_some());
    assert!(status.storage_available_bytes.is_some());

    // Read-only share browsing/download works by default; inbox is denied.
    let virtual_root = tester
        .fs_list_dir(localhost, server.port, "/".to_string())
        .await
        .expect("list virtual share root");
    let root_paths: Vec<&str> = virtual_root
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert!(root_paths.contains(&"/photos"));
    assert!(!root_paths.contains(&"/inbox"));
    let photos = tester
        .fs_list_dir(localhost, server.port, "/photos".to_string())
        .await
        .expect("list photos share");
    assert_eq!(photos[0].path, "/photos/hello.txt");
    let download_dir = root.join("downloads");
    std::fs::create_dir_all(&download_dir).unwrap();
    tester
        .fs_download_file(
            localhost,
            server.port,
            "/photos/hello.txt".to_string(),
            download_dir.join("hello.txt"),
        )
        .await
        .expect("download from read-only share");
    assert_eq!(
        std::fs::read(download_dir.join("hello.txt")).unwrap(),
        b"hello from share"
    );
    assert!(
        tester
            .fs_list_dir(localhost, server.port, "/inbox".to_string())
            .await
            .is_err(),
        "inbox must require an explicit inbox.read grant"
    );

    // Grant inbox.read + write a file into the inbox; it becomes browsable.
    let updated = server.cli_json(&[
        "--json",
        "grants",
        "set",
        "Tester",
        "status.read",
        "shares.read",
        "inbox.read",
    ]);
    assert_eq!(updated["grants"].as_array().unwrap().len(), 3);
    std::fs::write(server.paths.inbox.join("arrived.txt"), b"inbox data").unwrap();
    let info = tester
        .fetch_node_info_for_device(&server_id, localhost, server.port)
        .await
        .expect("node info after grant");
    assert!(info.granted.contains(DeviceCapability::InboxRead));
    let root_paths: Vec<String> = tester
        .fs_list_dir(localhost, server.port, "/".to_string())
        .await
        .expect("listed root with inbox")
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert!(root_paths.iter().any(|path| path == "/inbox"));
    let inbox = tester
        .fs_list_dir(localhost, server.port, "/inbox".to_string())
        .await
        .expect("list inbox with grant");
    assert!(inbox.iter().any(|entry| entry.name == "arrived.txt"));

    // Revoke every optional grant: node info still works, but status/shares/inbox do not.
    server.cli_json(&["--json", "grants", "set", "Tester"]);
    let info = tester
        .fetch_node_info_for_device(&server_id, localhost, server.port)
        .await
        .expect("node info without optional grants");
    assert!(info.granted.contains(DeviceCapability::FilesSend));
    assert!(!info.granted.contains(DeviceCapability::StatusRead));
    assert!(!info.granted.contains(DeviceCapability::SharesRead));
    assert!(!info.granted.contains(DeviceCapability::InboxRead));
    let status_error = tester
        .fetch_server_status_for_device(&server_id, localhost, server.port)
        .await
        .expect_err("status RPC must require status.read");
    assert!(
        status_error.to_string().contains("Permission denied"),
        "{status_error}"
    );
    assert!(
        tester
            .fs_list_dir(localhost, server.port, "/".to_string())
            .await
            .is_err(),
        "share browsing must fail without shares.read"
    );

    tester.shutdown().await;
    server.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_client_upload_is_rejected_and_never_lands_in_inbox() {
    let root = test_root("untrusted-send");
    let mut daemon = TestDaemon::new(&root.join("daemon"), "Daemon A", "");
    daemon.start();

    let rogue = ConnectedClient::new_with_ip(
        "Rogue Client".to_string(),
        DeviceType::Unknown,
        free_port(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(root.join("rogue").join("storage")),
    )
    .await
    .expect("rogue client init");
    let mut events = rogue.subscribe();

    let source = root.join("unsolicited.txt");
    std::fs::write(&source, b"must be rejected").unwrap();
    let transfer_id = rogue
        .send_file(IpAddr::V4(Ipv4Addr::LOCALHOST), daemon.port, source.clone())
        .await
        .expect("rogue send should start and be rejected by the daemon");

    let outcome = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("rogue event") {
                ConnectedEvent::TransferFailed { id, error } if id == transfer_id => {
                    return error;
                }
                ConnectedEvent::TransferCompleted { id, .. } if id == transfer_id => {
                    panic!("untrusted transfer unexpectedly completed");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("daemon did not reject the untrusted transfer in time");
    assert!(
        outcome.to_ascii_lowercase().contains("declin")
            || outcome.to_ascii_lowercase().contains("reject"),
        "unexpected rejection error: {outcome}"
    );
    assert!(
        !daemon.paths.inbox.join("unsolicited.txt").exists(),
        "untrusted file must not be written to the inbox"
    );
    let history = daemon.cli_json(&["--json", "transfers"]);
    assert_eq!(
        history.as_array().unwrap().len(),
        0,
        "rejected untrusted uploads must not become completed history: {history}"
    );

    rogue.shutdown().await;
    daemon.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn single_instance_stale_socket_and_config_workflow() {
    let root = test_root("lifecycle");
    let mut daemon = TestDaemon::new(&root.join("daemon"), "Lifecycle Daemon", "");
    daemon.start();
    let first_identity = daemon.cli_json(&["--json", "status"])["device_id"].clone();

    // Raw IPC clients must complete the versioned hello first, and malformed
    // frames only terminate their own connection.
    let no_hello = first_json_line(&raw_ipc(
        &daemon.paths.socket,
        &[b"{\"type\":\"status\"}\n"],
    ));
    assert_eq!(no_hello["type"], "error");
    assert_eq!(no_hello["data"]["code"], "bad_request");
    assert!(
        no_hello["data"]["message"]
            .as_str()
            .unwrap()
            .contains("hello required")
    );

    let bad_version = first_json_line(&raw_ipc(
        &daemon.paths.socket,
        &[b"{\"type\":\"hello\",\"data\":{\"protocol_version\":999}}\n"],
    ));
    assert_eq!(bad_version["type"], "error");
    assert_eq!(bad_version["data"]["code"], "unsupported");

    let hello: &[u8] = b"{\"type\":\"hello\",\"data\":{\"protocol_version\":1}}\n";
    let malformed = raw_ipc(&daemon.paths.socket, &[hello, b"not json\n"]);
    assert_eq!(first_json_line(&malformed)["type"], "hello");
    assert!(
        daemon.cli_output(&["--json", "status"]).status.success(),
        "malformed IPC input must not affect the daemon"
    );

    // A second daemon on the same paths must fail quickly and leave the first running.
    let conflict_log = root.join("conflict.log");
    let log = File::create(&conflict_log).unwrap();
    let stderr = log.try_clone().unwrap();
    let mut command = Command::new(CONNECTEDD);
    clean_env(&mut command);
    command.env(
        "CONNECTED_NODE_LOCK",
        daemon.paths.runtime.parent().unwrap().join("mode.lock"),
    );
    command
        .arg("--config")
        .arg(&daemon.paths.config)
        .arg("--socket")
        .arg(&daemon.paths.socket)
        .arg("--data-dir")
        .arg(&daemon.paths.data)
        .arg("--state-dir")
        .arg(&daemon.paths.state)
        .arg("--runtime-dir")
        .arg(&daemon.paths.runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr));
    let mut second = command.spawn().expect("spawn conflicting daemon");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = second.try_wait().unwrap() {
            assert!(!status.success(), "second daemon must fail");
            break;
        }
        if Instant::now() >= deadline {
            let _ = second.kill();
            let _ = second.wait();
            panic!("second daemon did not exit");
        }
        thread::sleep(Duration::from_millis(50));
    }
    let conflict_text = std::fs::read_to_string(&conflict_log).unwrap_or_default();
    assert!(
        conflict_text.contains("already running") || conflict_text.contains("already"),
        "unexpected conflict output: {conflict_text}"
    );
    assert!(daemon.cli_output(&["--json", "status"]).status.success());

    // SIGKILL leaves a stale socket. Restart must clean it up safely and resume.
    daemon.kill();
    assert!(
        daemon.paths.socket.exists(),
        "SIGKILL should leave the socket behind"
    );
    daemon.restart();
    let restarted = daemon.cli_json(&["--json", "status"]);
    assert_eq!(restarted["device_id"], first_identity);

    // Incoming bypass requests list and single-instance checking are unit-tested;
    // CLI-level rejection of bad operations should use the request-failure code.
    let bad = daemon.cli_output(&["--json", "cancel", "does-not-exist"]);
    assert_eq!(bad.status.code(), Some(4));

    daemon.stop();
    assert!(!daemon.paths.socket.exists());

    // Friendly help output and per-command explanations.
    let help = Command::new(CONNECTED)
        .arg("help")
        .output()
        .expect("connected help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    for expected in [
        "connected setup",
        "connected pair",
        "connected stop",
        "connected disable autostart",
        "connected logs",
    ] {
        assert!(
            help_text.contains(expected),
            "help missing {expected}: {help_text}"
        );
    }
    let stop_help = Command::new(CONNECTED)
        .args(["help", "stop"])
        .output()
        .expect("connected help stop");
    assert!(stop_help.status.success());
    assert!(String::from_utf8_lossy(&stop_help.stdout).contains("stop the running server"));
    let unknown_help = Command::new(CONNECTED)
        .args(["help", "not-a-command"])
        .output()
        .expect("connected help unknown");
    assert_eq!(unknown_help.status.code(), Some(4));

    // Config init/check workflow.
    let config_path = root.join("fresh").join("config.toml");
    let mut init = Command::new(CONNECTED);
    clean_env(&mut init);
    let output = init
        .arg("--config")
        .arg(&config_path)
        .args(["--json", "config", "init"])
        .output()
        .unwrap();
    assert!(output.status.success(), "config init failed: {:?}", output);
    assert!(config_path.exists());
    let mut check = Command::new(CONNECTED);
    clean_env(&mut check);
    let output = check
        .arg("--config")
        .arg(&config_path)
        .args(["--json", "config", "check"])
        .output()
        .unwrap();
    assert!(output.status.success(), "config check failed: {:?}", output);
    let checked: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(checked["ok"], true);
    assert_eq!(checked["config_exists"], true);
    // A second init without --force must not overwrite.
    let mut init_again = Command::new(CONNECTED);
    clean_env(&mut init_again);
    let output = init_again
        .arg("--config")
        .arg(&config_path)
        .args(["config", "init"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));

    let _ = std::fs::remove_dir_all(&root);
}
