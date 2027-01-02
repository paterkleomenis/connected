//! Persistent transfer history.
//!
//! Only start and terminal records are written; progress updates stay in
//! memory. On startup any record still marked active is normalized to
//! `interrupted`, because v1 does not resume in-flight transfers.

use crate::ipc::{TransferInfo, TransferStatus};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;

const HISTORY_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct HistoryFile {
    version: u32,
    transfers: Vec<TransferInfo>,
}

/// Keep all active records plus the newest `limit` terminal records.
pub fn trim_transfers(records: &mut Vec<TransferInfo>, limit: usize) {
    let (mut active, mut terminal): (Vec<_>, Vec<_>) = records
        .drain(..)
        .partition(|record| !record.status.is_terminal());

    terminal.sort_by_key(|record| {
        (
            record.completed_at.unwrap_or(record.started_at),
            record.started_at,
        )
    });
    if terminal.len() > limit {
        terminal.drain(0..terminal.len() - limit);
    }
    active.extend(terminal);
    active.sort_by_key(|record| record.started_at);
    *records = active;
}

pub fn load_history(path: &Path, now: u64, limit: usize) -> Vec<TransferInfo> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(path = %path.display(), "failed to read transfer history: {error}");
            return Vec::new();
        }
    };

    let mut file: HistoryFile = match serde_json::from_slice::<HistoryFile>(&bytes) {
        Ok(file) if file.version == HISTORY_VERSION => file,
        Ok(file) => {
            tracing::warn!(
                path = %path.display(),
                version = file.version,
                "unsupported transfer history version; starting with empty history"
            );
            return Vec::new();
        }
        Err(error) => {
            let backup = path.with_extension(format!("json.corrupt.{now}"));
            tracing::warn!(
                path = %path.display(),
                backup = %backup.display(),
                "transfer history is corrupt; moving it aside: {error}"
            );
            if let Err(rename_error) = std::fs::rename(path, &backup) {
                tracing::warn!("failed to move corrupt history aside: {rename_error}");
            }
            return Vec::new();
        }
    };

    for record in &mut file.transfers {
        if record.status == TransferStatus::Active {
            record.status = TransferStatus::Interrupted;
            record.error = Some("daemon stopped before transfer finished".to_string());
            record.completed_at = Some(now);
        }
    }
    trim_transfers(&mut file.transfers, limit);
    file.transfers
}

pub fn save_history(path: &Path, transfers: &[TransferInfo]) -> Result<()> {
    let Some(parent) = path.parent() else {
        bail!("history path has no parent directory: {}", path.display());
    };
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create history directory {}", parent.display()))?;

    let file = HistoryFile {
        version: HISTORY_VERSION,
        transfers: transfers.to_vec(),
    };
    // Compact JSON keeps frequent atomic rewrites small; the file is a state
    // store, not a human-facing report (`connected transfers` is that view).
    let bytes = serde_json::to_vec(&file).context("failed to serialize transfer history")?;
    let tmp_path = path.with_extension(format!("json.tmp.{}", std::process::id()));

    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options
            .open(&tmp_path)
            .with_context(|| format!("failed to create {}", tmp_path.display()))?;
        output
            .write_all(&bytes)
            .with_context(|| format!("failed to write {}", tmp_path.display()))?;
        output
            .sync_all()
            .with_context(|| format!("failed to sync {}", tmp_path.display()))?;
    }

    std::fs::rename(&tmp_path, path)
        .with_context(|| format!("failed to replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::TransferDirection;

    fn record(id: &str, status: TransferStatus, started_at: u64) -> TransferInfo {
        TransferInfo {
            id: id.to_string(),
            direction: TransferDirection::Incoming,
            peer: "peer".to_string(),
            peer_device_id: None,
            filename: format!("{id}.bin"),
            source_path: None,
            destination_path: None,
            bytes_total: 10,
            bytes_transferred: 10,
            status,
            error: None,
            started_at,
            completed_at: (status != TransferStatus::Active).then_some(started_at + 1),
        }
    }

    #[test]
    fn trims_old_terminal_records_but_keeps_active() {
        let mut records = vec![
            record("old", TransferStatus::Completed, 1),
            record("new", TransferStatus::Failed, 3),
            record("mid", TransferStatus::Completed, 2),
            record("active", TransferStatus::Active, 0),
        ];
        trim_transfers(&mut records, 2);
        let ids: Vec<_> = records.iter().map(|r| r.id.as_str()).collect();
        assert!(ids.contains(&"active"));
        assert!(ids.contains(&"mid"));
        assert!(ids.contains(&"new"));
        assert!(!ids.contains(&"old"));
    }

    #[test]
    fn load_marks_active_as_interrupted_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!(
            "connected-daemon-history-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");

        save_history(
            &path,
            &[
                record("done", TransferStatus::Completed, 1),
                record("live", TransferStatus::Active, 2),
            ],
        )
        .unwrap();

        let loaded = load_history(&path, 100, 10);
        assert_eq!(loaded.len(), 2);
        let live = loaded.iter().find(|r| r.id == "live").unwrap();
        assert_eq!(live.status, TransferStatus::Interrupted);
        assert_eq!(live.completed_at, Some(100));
        let done = loaded.iter().find(|r| r.id == "done").unwrap();
        assert_eq!(done.status, TransferStatus::Completed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_history_is_moved_aside() {
        let dir = std::env::temp_dir().join(format!(
            "connected-daemon-history-corrupt-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");
        std::fs::write(&path, b"{not json").unwrap();

        let loaded = load_history(&path, 42, 10);
        assert!(loaded.is_empty());
        assert!(!path.exists());
        assert!(dir.join("history.json.corrupt.42").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
