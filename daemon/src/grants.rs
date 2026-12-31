//! Persistent per-device server grants.
//!
//! File send/receive is inherent to being a trusted Connected peer. The grants
//! stored here control the server-specific extras (status, shares, inbox).
//! A missing entry means the default: `status.read` and `shares.read` (guarded
//! by the server's configured read-only shares).

use anyhow::{Context, Result, bail};
use connected_core::{DeviceCapabilities, DeviceCapability};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

const GRANTS_VERSION: u32 = 1;

/// Capabilities an administrator may toggle per device on a server.
pub const OPTIONAL_GRANTS: &[DeviceCapability] = &[
    DeviceCapability::StatusRead,
    DeviceCapability::SharesRead,
    DeviceCapability::InboxRead,
];

pub fn default_optional_grants() -> DeviceCapabilities {
    // Configured read-only shares are intended to be usable by trusted devices
    // out of the box; inbox browsing and revocation remain explicit admin
    // decisions via `connected grants set`.
    DeviceCapabilities::from_list([DeviceCapability::StatusRead, DeviceCapability::SharesRead])
}

pub fn effective_server_grants(optional: &DeviceCapabilities) -> DeviceCapabilities {
    let mut result = DeviceCapabilities::from_list([
        DeviceCapability::FilesSend,
        DeviceCapability::FilesReceive,
    ]);
    for capability in OPTIONAL_GRANTS {
        if optional.contains(*capability) {
            result.insert(*capability);
        }
    }
    result
}

pub fn validate_optional_grants(capabilities: &DeviceCapabilities) -> Result<()> {
    for capability in capabilities.iter() {
        if !OPTIONAL_GRANTS.contains(&capability) {
            bail!(
                "capability '{}' cannot be configured as an optional server grant (allowed: {})",
                capability.as_str(),
                OPTIONAL_GRANTS
                    .iter()
                    .map(|capability| capability.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GrantEntry {
    #[serde(default)]
    device_id: Option<String>,
    capabilities: DeviceCapabilities,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GrantsFile {
    version: u32,
    grants: HashMap<String, GrantEntry>,
}

pub struct GrantsStore {
    path: PathBuf,
    grants: Mutex<HashMap<String, GrantEntry>>,
}

impl GrantsStore {
    pub fn load(path: PathBuf) -> Self {
        let mut grants = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<GrantsFile>(&bytes) {
                Ok(file) if file.version == GRANTS_VERSION => file.grants,
                Ok(file) => {
                    tracing::warn!(
                        path = %path.display(),
                        version = file.version,
                        "unsupported grants file version; starting with default grants"
                    );
                    HashMap::new()
                }
                Err(error) => {
                    let backup = path.with_extension(format!(
                        "json.corrupt.{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs()
                    ));
                    tracing::warn!(
                        path = %path.display(),
                        "grants file is corrupt; moving it aside: {error}"
                    );
                    let _ = std::fs::rename(&path, backup);
                    HashMap::new()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => {
                tracing::warn!(path = %path.display(), "failed to read grants file: {error}");
                HashMap::new()
            }
        };
        // Normalize legacy/invalid entries on load.
        grants.retain(|_, entry| validate_optional_grants(&entry.capabilities).is_ok());
        Self {
            path,
            grants: Mutex::new(grants),
        }
    }

    pub fn effective_optional(&self, fingerprint: &str) -> DeviceCapabilities {
        self.grants
            .lock()
            .get(fingerprint)
            .map(|entry| entry.capabilities.clone())
            .unwrap_or_else(default_optional_grants)
    }

    pub fn effective_granted(&self, fingerprint: &str) -> DeviceCapabilities {
        effective_server_grants(&self.effective_optional(fingerprint))
    }

    pub fn has_optional(&self, fingerprint: &str, capability: DeviceCapability) -> bool {
        self.effective_optional(fingerprint).contains(capability)
    }

    pub fn set(
        &self,
        fingerprint: &str,
        device_id: Option<String>,
        capabilities: DeviceCapabilities,
    ) -> Result<()> {
        validate_optional_grants(&capabilities)?;
        let mut grants = self.grants.lock();
        grants.insert(
            fingerprint.to_string(),
            GrantEntry {
                device_id,
                capabilities,
            },
        );
        self.save_locked(&grants)
    }

    pub fn remove_fingerprint(&self, fingerprint: &str) -> Result<()> {
        let mut grants = self.grants.lock();
        if grants.remove(fingerprint).is_some() {
            self.save_locked(&grants)?;
        }
        Ok(())
    }

    pub fn remove_device(&self, device_id: &str) -> Result<()> {
        let mut grants = self.grants.lock();
        let before = grants.len();
        grants.retain(|_, entry| entry.device_id.as_deref() != Some(device_id));
        if grants.len() != before {
            self.save_locked(&grants)?;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> HashMap<String, (Option<String>, DeviceCapabilities)> {
        self.grants
            .lock()
            .iter()
            .map(|(fingerprint, entry)| {
                (
                    fingerprint.clone(),
                    (entry.device_id.clone(), entry.capabilities.clone()),
                )
            })
            .collect()
    }

    fn save_locked(&self, grants: &HashMap<String, GrantEntry>) -> Result<()> {
        let Some(parent) = self.path.parent() else {
            bail!("grants path has no parent: {}", self.path.display());
        };
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create grants directory {}", parent.display()))?;
        let bytes = serde_json::to_vec(&GrantsFile {
            version: GRANTS_VERSION,
            grants: grants.clone(),
        })
        .context("failed to serialize grants")?;
        let tmp = self
            .path
            .with_extension(format!("json.tmp.{}", std::process::id()));
        {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options
                .open(&tmp)
                .with_context(|| format!("failed to create {}", tmp.display()))?;
            file.write_all(&bytes)
                .with_context(|| format!("failed to write {}", tmp.display()))?;
            file.sync_all()
                .with_context(|| format!("failed to sync {}", tmp.display()))?;
        }
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("failed to replace {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!(
                "connected-grants-{label}-{}",
                uuid::Uuid::new_v4().simple()
            ))
            .join("grants.json")
    }

    #[test]
    fn defaults_to_status_only_and_persists_explicit_grants() {
        let path = temp_path("roundtrip");
        let store = GrantsStore::load(path.clone());
        assert!(store.has_optional("fp-a", DeviceCapability::StatusRead));
        assert!(store.has_optional("fp-a", DeviceCapability::SharesRead));
        assert!(!store.has_optional("fp-a", DeviceCapability::InboxRead));

        let caps = DeviceCapabilities::from_list([
            DeviceCapability::StatusRead,
            DeviceCapability::SharesRead,
            DeviceCapability::InboxRead,
        ]);
        store
            .set("fp-a", Some("device-a".to_string()), caps.clone())
            .unwrap();

        let reloaded = GrantsStore::load(path.clone());
        assert_eq!(reloaded.effective_optional("fp-a"), caps);
        assert!(
            reloaded
                .effective_granted("fp-a")
                .contains(DeviceCapability::FilesSend)
        );
        assert!(
            reloaded
                .effective_granted("fp-a")
                .contains(DeviceCapability::SharesRead)
        );

        reloaded.remove_device("device-a").unwrap();
        let after = GrantsStore::load(path.clone());
        assert!(!after.has_optional("fp-a", DeviceCapability::InboxRead));
        assert!(after.has_optional("fp-a", DeviceCapability::StatusRead));
        assert!(after.has_optional("fp-a", DeviceCapability::SharesRead));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn rejects_non_server_capabilities_and_removal_by_device() {
        let path = temp_path("validation");
        let store = GrantsStore::load(path.clone());
        let invalid = DeviceCapabilities::from_list([DeviceCapability::Clipboard]);
        assert!(store.set("fp", None, invalid).is_err());

        let valid = DeviceCapabilities::from_list([DeviceCapability::InboxRead]);
        store
            .set("fp", Some("dev".to_string()), valid.clone())
            .unwrap();
        assert!(
            store
                .effective_optional("fp")
                .contains(DeviceCapability::InboxRead)
        );
        store.remove_fingerprint("fp").unwrap();
        assert!(
            store
                .effective_optional("fp")
                .contains(DeviceCapability::StatusRead)
        );
        assert!(
            !store
                .effective_optional("fp")
                .contains(DeviceCapability::InboxRead)
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
