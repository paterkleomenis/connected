//! Local event hooks.
//!
//! Hooks are configured by the daemon's own local administrator. They are
//! launched directly (never through a shell), receive peer-controlled values
//! as literal argv entries / stdin JSON, and are deliberately best-effort:
//! failures are logged and never retried.

use crate::config::HookConfig;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

pub const MAX_PENDING_HOOKS: usize = 64;
pub const MAX_CONCURRENT_HOOKS: usize = 4;
const MAX_LOGGED_OUTPUT: usize = 2048;
const MAX_CAPTURED_OUTPUT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
pub enum HookEvent {
    #[serde(rename = "transfer.received")]
    TransferReceived,
    #[serde(rename = "transfer.failed")]
    TransferFailed,
    #[serde(rename = "device.trusted")]
    DeviceTrusted,
    #[serde(rename = "device.unpaired")]
    DeviceUnpaired,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::TransferReceived => "transfer.received",
            HookEvent::TransferFailed => "transfer.failed",
            HookEvent::DeviceTrusted => "device.trusted",
            HookEvent::DeviceUnpaired => "device.unpaired",
        }
    }

    pub fn placeholders(self) -> &'static [&'static str] {
        match self {
            HookEvent::TransferReceived => &[
                "transfer_id",
                "path",
                "filename",
                "peer",
                "size",
                "direction",
            ],
            HookEvent::TransferFailed => &["transfer_id", "filename", "peer", "error", "direction"],
            HookEvent::DeviceTrusted | HookEvent::DeviceUnpaired => {
                &["device_id", "name", "fingerprint"]
            }
        }
    }
}

/// Validate an argv template. The executable must be an absolute path and
/// cannot contain placeholders. Placeholders are only valid inside arguments.
pub fn validate_hook(hook: &HookConfig) -> Result<()> {
    let Some(executable) = hook.command.first() else {
        bail!("hook command must not be empty");
    };
    if executable.is_empty() {
        bail!("hook executable must not be empty");
    }
    if executable.contains('{') || executable.contains('}') {
        bail!("hook executable must be a literal absolute path (no placeholders)");
    }
    if !std::path::Path::new(executable).is_absolute() {
        bail!("hook executable must be an absolute path: {executable}");
    }
    if hook.timeout_secs == 0 || hook.timeout_secs > 3600 {
        bail!("hook timeout_secs must be between 1 and 3600");
    }

    let allowed = hook.event.placeholders();
    for arg in &hook.command[1..] {
        for placeholder in parse_placeholders(arg)? {
            if !allowed.contains(&placeholder.as_str()) {
                bail!(
                    "placeholder '{{{placeholder}}}' is not available for event '{}'",
                    hook.event.as_str()
                );
            }
        }
    }
    Ok(())
}

fn parse_placeholders(template: &str) -> Result<Vec<String>> {
    let mut placeholders = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            bail!("unterminated placeholder in hook argument: {template}");
        };
        let name = &after[..end];
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit())
        {
            bail!("invalid placeholder '{{{name}}}' in hook argument");
        }
        placeholders.push(name.to_string());
        rest = &after[end + 1..];
    }
    if rest.contains('}') {
        bail!("unmatched '}}' in hook argument: {template}");
    }
    Ok(placeholders)
}

fn render_argument(template: &str, fields: &BTreeMap<String, String>) -> String {
    let mut result = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            result.push_str(&rest[start..]);
            return result;
        };
        let name = &after[..end];
        if let Some(value) = fields.get(name) {
            result.push_str(value);
        } else {
            result.push('{');
            result.push_str(name);
            result.push('}');
        }
        rest = &after[end + 1..];
    }
    result.push_str(rest);
    result
}

#[derive(Clone)]
pub struct HookRunner {
    hooks: Arc<Vec<HookConfig>>,
    permits: Arc<Semaphore>,
    pending: Arc<AtomicUsize>,
}

struct PendingGuard(Arc<AtomicUsize>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl HookRunner {
    pub fn new(hooks: Vec<HookConfig>) -> Self {
        Self {
            hooks: Arc::new(hooks),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_HOOKS)),
            pending: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Queue hooks matching `event`. Safe to call from async contexts; each
    /// hook runs in its own task with bounded concurrency and queue depth.
    pub fn dispatch(&self, event: HookEvent, fields: BTreeMap<String, String>, payload: Value) {
        for hook in self.hooks.iter().filter(|hook| hook.event == event) {
            if self.pending.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING_HOOKS {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                tracing::warn!(event = event.as_str(), "hook queue is full; dropping event");
                continue;
            }
            let guard = PendingGuard(self.pending.clone());
            let permits = self.permits.clone();
            let hook = hook.clone();
            let fields = fields.clone();
            let payload = payload.clone();
            tokio::spawn(async move {
                let _guard = guard;
                let Ok(_permit) = permits.acquire_owned().await else {
                    return;
                };
                if let Err(error) = run_hook(&hook, &fields, &payload).await {
                    tracing::warn!(
                        event = hook.event.as_str(),
                        executable = %hook.command[0],
                        "hook failed: {error:#}"
                    );
                }
            });
        }
    }
}

async fn run_hook(
    hook: &HookConfig,
    fields: &BTreeMap<String, String>,
    payload: &Value,
) -> Result<()> {
    let mut command = tokio::process::Command::new(&hook.command[0]);
    for arg in &hook.command[1..] {
        command.arg(render_argument(arg, fields));
    }
    command
        .env("CONNECTED_EVENT", hook.event.as_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in fields {
        command.env(format!("CONNECTED_{}", key.to_ascii_uppercase()), value);
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("failed to spawn hook executable {}", hook.command[0]))?;

    // Drain both pipes concurrently while capturing only a bounded prefix.
    // This keeps a chatty hook from blocking on a full pipe or growing
    // daemon memory without bound.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(pipe) => drain_capped(pipe, MAX_CAPTURED_OUTPUT_BYTES).await,
            None => Vec::new(),
        }
    });
    let stderr_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(pipe) => drain_capped(pipe, MAX_CAPTURED_OUTPUT_BYTES).await,
            None => Vec::new(),
        }
    });

    if let Some(mut stdin) = child.stdin.take() {
        let bytes = serde_json::to_vec(payload)?;
        let write_result = async {
            stdin.write_all(&bytes).await?;
            stdin.write_all(b"\n").await
        }
        .await;
        if let Err(error) = write_result {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(error).context("failed to write hook stdin");
        }
    }

    let status =
        match tokio::time::timeout(Duration::from_secs(hook.timeout_secs), child.wait()).await {
            Ok(result) => result.context("failed to wait for hook process")?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                bail!("hook timed out after {}s", hook.timeout_secs);
            }
        };
    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let stderr = truncate_output(&stderr);
        bail!("exited with {status}: {stderr}");
    }

    if !stdout.is_empty() || !stderr.is_empty() {
        tracing::debug!(
            event = hook.event.as_str(),
            stdout = %truncate_output(&stdout),
            stderr = %truncate_output(&stderr),
            "hook output"
        );
    }
    Ok(())
}

async fn drain_capped<R: tokio::io::AsyncRead + Unpin>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if captured.len() < limit {
                    let take = (limit - captured.len()).min(read);
                    captured.extend_from_slice(&buffer[..take]);
                }
            }
        }
    }
    captured
}

fn truncate_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_LOGGED_OUTPUT {
        return trimmed.to_string();
    }
    let mut result: String = trimmed.chars().take(MAX_LOGGED_OUTPUT).collect();
    result.push_str("… (truncated)");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(event: HookEvent, command: &[&str]) -> HookConfig {
        HookConfig {
            event,
            command: command.iter().map(|s| s.to_string()).collect(),
            timeout_secs: 5,
        }
    }

    #[test]
    fn validates_known_placeholders_and_rejects_unknown_ones() {
        assert!(
            validate_hook(&hook(
                HookEvent::TransferReceived,
                &["/bin/echo", "{path}", "{peer}"]
            ))
            .is_ok()
        );
        assert!(
            validate_hook(&hook(
                HookEvent::TransferReceived,
                &["/bin/echo", "{fingerprint}"]
            ))
            .is_err()
        );
        assert!(validate_hook(&hook(HookEvent::DeviceTrusted, &["relative"])).is_err());
        assert!(validate_hook(&hook(HookEvent::DeviceTrusted, &["/bin/{name}", "arg"])).is_err());
    }

    #[test]
    fn renders_placeholders_literally_without_shell_expansion() {
        let mut fields = BTreeMap::new();
        fields.insert(
            "path".to_string(),
            "/tmp/a b; $(touch /tmp/pwned)".to_string(),
        );
        assert_eq!(
            render_argument("--source={path}", &fields),
            "--source=/tmp/a b; $(touch /tmp/pwned)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn slow_hook_is_killed_and_nonzero_exit_is_an_error() {
        let mut slow = hook(HookEvent::DeviceTrusted, &["/bin/sh", "-c", "sleep 10"]);
        slow.timeout_secs = 1;
        let started = std::time::Instant::now();
        let error = run_hook(&slow, &BTreeMap::new(), &serde_json::json!({}))
            .await
            .expect_err("slow hook must time out");
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let failing = hook(HookEvent::DeviceTrusted, &["/bin/sh", "-c", "exit 7"]);
        let error = run_hook(&failing, &BTreeMap::new(), &serde_json::json!({}))
            .await
            .expect_err("non-zero hook exit must fail");
        assert!(error.to_string().contains("exited with"), "{error:#}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn chatty_hook_output_is_drained_without_blocking_or_unbounded_buffering() {
        // 256 KiB is larger than a typical pipe buffer; the daemon must drain
        // stdout while the child runs while retaining only a bounded prefix.
        let chatty = hook(
            HookEvent::DeviceTrusted,
            &[
                "/bin/sh",
                "-c",
                "dd if=/dev/zero bs=1024 count=256 2>/dev/null",
            ],
        );
        let started = std::time::Instant::now();
        run_hook(&chatty, &BTreeMap::new(), &serde_json::json!({}))
            .await
            .expect("chatty hook should finish");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
