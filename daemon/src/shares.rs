//! Read-only server shares exposed through core's peer-aware filesystem API.
//!
//! Clients see a virtual root containing one directory per configured share
//! (when granted `shares.read`) and a built-in `/inbox` directory (when granted
//! `inbox.read`). Paths never leave their configured root; symlinks that
//! escape a root are rejected and child symlinks are not listed.

use crate::config::ShareConfig;
use crate::grants::GrantsStore;
use connected_core::filesystem::{FilesystemProvider, FsEntry, FsEntryType};
use connected_core::{ConnectedError, DeviceCapability, Result, ShareMode, ShareSummary};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

const MAX_FS_READ_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ResolvedShare {
    pub id: String,
    pub name: String,
    pub mode: ShareMode,
    /// Canonical root when the configured directory exists and is a real dir.
    pub root: Option<PathBuf>,
    pub warning: Option<String>,
}

pub fn resolve_shares(config_dir: &Path, shares: &[ShareConfig]) -> Vec<ResolvedShare> {
    shares
        .iter()
        .map(|share| {
            let raw = if share.path.is_absolute() {
                share.path.clone()
            } else {
                config_dir.join(&share.path)
            };
            match fs::canonicalize(&raw) {
                Ok(root) if root.is_dir() => ResolvedShare {
                    id: share.id.clone(),
                    name: share.name.clone(),
                    mode: share.mode.clone(),
                    root: Some(root),
                    warning: None,
                },
                Ok(_) => ResolvedShare {
                    id: share.id.clone(),
                    name: share.name.clone(),
                    mode: share.mode.clone(),
                    root: None,
                    warning: Some(format!(
                        "share '{}' path {} is not a directory",
                        share.id,
                        raw.display()
                    )),
                },
                Err(error) => ResolvedShare {
                    id: share.id.clone(),
                    name: share.name.clone(),
                    mode: share.mode.clone(),
                    root: None,
                    warning: Some(format!(
                        "share '{}' path {} is unavailable: {error}",
                        share.id,
                        raw.display()
                    )),
                },
            }
        })
        .collect()
}

impl ResolvedShare {
    pub fn summary(&self) -> ShareSummary {
        ShareSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            mode: self.mode.clone(),
            available: self.root.is_some(),
        }
    }
}

pub struct ServerFilesystemProvider {
    inbox: PathBuf,
    shares: Vec<ResolvedShare>,
    grants: Arc<GrantsStore>,
}

impl ServerFilesystemProvider {
    pub fn new(
        inbox: PathBuf,
        shares: Vec<ResolvedShare>,
        grants: Arc<GrantsStore>,
    ) -> Result<Self> {
        let inbox = fs::canonicalize(&inbox).unwrap_or(inbox);
        Ok(Self {
            inbox,
            shares,
            grants,
        })
    }

    fn normalize_virtual(path: &str) -> Result<Vec<String>> {
        let trimmed = path.trim_matches('/');
        let mut components = Vec::new();
        if trimmed.is_empty() {
            return Ok(components);
        }
        for component in trimmed.split('/') {
            if component.is_empty()
                || component == "."
                || component == ".."
                || component.contains('\\')
                || component.contains('\0')
            {
                return Err(ConnectedError::Filesystem("Invalid path".to_string()));
            }
            components.push(component.to_string());
        }
        Ok(components)
    }

    fn resolve_in_root(root: &Path, relative: &[String]) -> Result<PathBuf> {
        let candidate = relative
            .iter()
            .fold(root.to_path_buf(), |path, component| path.join(component));
        let canonical = if candidate.exists() {
            fs::canonicalize(&candidate).map_err(ConnectedError::Io)?
        } else if let Some(parent) = candidate.parent() {
            let parent = fs::canonicalize(parent).map_err(ConnectedError::Io)?;
            match candidate.file_name() {
                Some(name) => parent.join(name),
                None => parent,
            }
        } else {
            return Err(ConnectedError::Filesystem("Path not found".to_string()));
        };
        if !canonical.starts_with(root) {
            return Err(ConnectedError::Filesystem("Path escapes share".to_string()));
        }
        Ok(canonical)
    }

    /// Resolve a virtual path to `(root, relative components, last component path)`.
    /// Root-only paths (`/`, `/inbox`, `/share`) return the root with an empty
    /// relative component list.
    fn resolve_peer_path(
        &self,
        peer_fingerprint: &str,
        path: &str,
    ) -> Result<(PathBuf, Vec<String>)> {
        let components = Self::normalize_virtual(path)?;
        let Some(first) = components.first() else {
            return Err(ConnectedError::Filesystem(
                "Cannot read virtual root as a file".to_string(),
            ));
        };
        if first == "inbox" {
            if !self
                .grants
                .has_optional(peer_fingerprint, DeviceCapability::InboxRead)
            {
                return Err(ConnectedError::Filesystem(
                    "Permission denied: inbox.read grant required".to_string(),
                ));
            }
            return Ok((self.inbox.clone(), components[1..].to_vec()));
        }
        if !self
            .grants
            .has_optional(peer_fingerprint, DeviceCapability::SharesRead)
        {
            return Err(ConnectedError::Filesystem(
                "Permission denied: shares.read grant required".to_string(),
            ));
        }
        let Some(share) = self
            .shares
            .iter()
            .find(|share| share.id == *first && share.mode != ShareMode::UploadOnly)
        else {
            return Err(ConnectedError::Filesystem("Unknown share".to_string()));
        };
        let Some(root) = share.root.clone() else {
            return Err(ConnectedError::Filesystem(
                "Share is unavailable".to_string(),
            ));
        };
        Ok((root, components[1..].to_vec()))
    }

    fn virtual_child_path(parent: &str, name: &str) -> String {
        let parent = parent.trim_matches('/');
        if parent.is_empty() {
            format!("/{name}")
        } else {
            format!("/{parent}/{name}")
        }
    }

    fn entry_from_metadata(virtual_path: &str, name: String, metadata: &fs::Metadata) -> FsEntry {
        let entry_type = if metadata.is_dir() {
            FsEntryType::Directory
        } else {
            FsEntryType::File
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs());
        FsEntry {
            name,
            path: virtual_path.to_string(),
            entry_type,
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified,
        }
    }
}

impl FilesystemProvider for ServerFilesystemProvider {
    fn list_dir(&self, _path: &str) -> Result<Vec<FsEntry>> {
        Err(ConnectedError::Filesystem(
            "Server filesystem requires peer identity".to_string(),
        ))
    }

    fn read_file(&self, _path: &str, _offset: u64, _size: u64) -> Result<Vec<u8>> {
        Err(ConnectedError::Filesystem(
            "Server filesystem requires peer identity".to_string(),
        ))
    }

    fn write_file(&self, _path: &str, _offset: u64, _data: &[u8]) -> Result<u64> {
        Err(ConnectedError::Filesystem(
            "Server shares are read-only".to_string(),
        ))
    }

    fn get_metadata(&self, _path: &str) -> Result<FsEntry> {
        Err(ConnectedError::Filesystem(
            "Server filesystem requires peer identity".to_string(),
        ))
    }

    fn list_dir_for(&self, peer_fingerprint: &str, path: &str) -> Result<Vec<FsEntry>> {
        let components = Self::normalize_virtual(path)?;
        if components.is_empty() {
            let mut entries = Vec::new();
            if self
                .grants
                .has_optional(peer_fingerprint, DeviceCapability::InboxRead)
            {
                entries.push(FsEntry {
                    name: "Inbox".to_string(),
                    path: "/inbox".to_string(),
                    entry_type: FsEntryType::Directory,
                    size: 0,
                    modified: None,
                });
            }
            if self
                .grants
                .has_optional(peer_fingerprint, DeviceCapability::SharesRead)
            {
                for share in &self.shares {
                    if share.root.is_some() && share.mode != ShareMode::UploadOnly {
                        entries.push(FsEntry {
                            name: share.name.clone(),
                            path: format!("/{}", share.id),
                            entry_type: FsEntryType::Directory,
                            size: 0,
                            modified: None,
                        });
                    }
                }
            }
            if entries.is_empty() {
                return Err(ConnectedError::Filesystem(
                    "Permission denied: no readable shares granted".to_string(),
                ));
            }
            return Ok(entries);
        }

        let (root, relative) = self.resolve_peer_path(peer_fingerprint, path)?;
        let actual = Self::resolve_in_root(&root, &relative)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&actual).map_err(ConnectedError::Io)? {
            let entry = entry.map_err(ConnectedError::Io)?;
            let metadata = entry
                .path()
                .symlink_metadata()
                .map_err(ConnectedError::Io)?;
            // Do not expose symlinks (they can point outside the share root).
            if metadata.file_type().is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let virtual_path = Self::virtual_child_path(path, &name);
            entries.push(Self::entry_from_metadata(&virtual_path, name, &metadata));
        }
        entries.sort_by(|a, b| {
            matches!(b.entry_type, FsEntryType::Directory)
                .cmp(&matches!(a.entry_type, FsEntryType::Directory))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    fn read_file_for(
        &self,
        peer_fingerprint: &str,
        path: &str,
        offset: u64,
        size: u64,
    ) -> Result<Vec<u8>> {
        if size > MAX_FS_READ_BYTES {
            return Err(ConnectedError::Filesystem(format!(
                "Read size {} exceeds limit {}",
                size, MAX_FS_READ_BYTES
            )));
        }
        let (root, relative) = self.resolve_peer_path(peer_fingerprint, path)?;
        if relative.is_empty() {
            return Err(ConnectedError::Filesystem(
                "Cannot read a directory".to_string(),
            ));
        }
        let actual = Self::resolve_in_root(&root, &relative)?;
        let metadata = fs::symlink_metadata(&actual).map_err(ConnectedError::Io)?;
        if !metadata.is_file() {
            return Err(ConnectedError::Filesystem("Not a regular file".to_string()));
        }
        let mut file = File::open(&actual).map_err(ConnectedError::Io)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(ConnectedError::Io)?;
        let len = usize::try_from(size)
            .map_err(|_| ConnectedError::Filesystem("Read size is too large".to_string()))?;
        let mut data = vec![0u8; len];
        let read = file.read(&mut data).map_err(ConnectedError::Io)?;
        data.truncate(read);
        Ok(data)
    }

    fn get_metadata_for(&self, peer_fingerprint: &str, path: &str) -> Result<FsEntry> {
        let components = Self::normalize_virtual(path)?;
        if components.is_empty() {
            return Ok(FsEntry {
                name: String::new(),
                path: "/".to_string(),
                entry_type: FsEntryType::Directory,
                size: 0,
                modified: None,
            });
        }
        let (root, relative) = self.resolve_peer_path(peer_fingerprint, path)?;
        let actual = Self::resolve_in_root(&root, &relative)?;
        let metadata = fs::symlink_metadata(&actual).map_err(ConnectedError::Io)?;
        if metadata.file_type().is_symlink() {
            return Err(ConnectedError::Filesystem(
                "Symlinks are not exposed".to_string(),
            ));
        }
        let name = components.last().cloned().unwrap_or_default();
        Ok(Self::entry_from_metadata(
            &format!("/{}", components.join("/")),
            name,
            &metadata,
        ))
    }

    fn get_thumbnail_for(&self, _peer_fingerprint: &str, _path: &str) -> Result<Vec<u8>> {
        Err(ConnectedError::NotImplemented)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grants::GrantsStore;
    use connected_core::DeviceCapabilities;

    fn setup() -> (PathBuf, ServerFilesystemProvider) {
        let root = std::env::temp_dir().join(format!(
            "connected-shares-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let share_root = root.join("photos");
        let inbox = root.join("inbox");
        fs::create_dir_all(&share_root).unwrap();
        fs::create_dir_all(&inbox).unwrap();
        fs::write(share_root.join("hello.txt"), b"hello share").unwrap();
        fs::create_dir_all(&inbox).unwrap();
        let grants = Arc::new(GrantsStore::load(root.join("state/grants.json")));
        let shares = resolve_shares(
            &root,
            &[ShareConfig {
                id: "photos".to_string(),
                name: "Photos".to_string(),
                path: PathBuf::from("photos"),
                mode: ShareMode::ReadOnly,
            }],
        );
        let provider = ServerFilesystemProvider::new(inbox, shares, grants).expect("provider");
        (root, provider)
    }

    #[test]
    fn virtual_root_and_permissions_are_enforced() {
        let (root, provider) = setup();
        // Default trusted grants expose configured read-only shares but not inbox.
        let default_entries = provider.list_dir_for("peer", "/").unwrap();
        let default_paths: Vec<_> = default_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(default_paths, vec!["/photos"]);

        provider
            .grants
            .set(
                "peer",
                None,
                DeviceCapabilities::from_list([
                    DeviceCapability::SharesRead,
                    DeviceCapability::InboxRead,
                ]),
            )
            .unwrap();
        let root_entries = provider.list_dir_for("peer", "/").unwrap();
        let paths: Vec<_> = root_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert!(paths.contains(&"/photos"));
        assert!(paths.contains(&"/inbox"));

        let photos = provider.list_dir_for("peer", "/photos").unwrap();
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].path, "/photos/hello.txt");
        assert_eq!(
            provider
                .read_file_for("peer", "/photos/hello.txt", 0, 100)
                .unwrap(),
            b"hello share"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn traversal_and_symlink_escape_are_rejected() {
        let (root, provider) = setup();
        provider
            .grants
            .set(
                "peer",
                None,
                DeviceCapabilities::from_list([DeviceCapability::SharesRead]),
            )
            .unwrap();
        assert!(provider.list_dir_for("peer", "/photos/../inbox").is_err());
        assert!(
            provider
                .read_file_for("peer", "/photos/../../etc/passwd", 0, 10)
                .is_err()
        );

        #[cfg(unix)]
        {
            let outside = root.join("outside.txt");
            fs::write(&outside, b"secret").unwrap();
            std::os::unix::fs::symlink(&outside, root.join("photos/link.txt")).unwrap();
            // Symlinks are omitted from listings and rejected on direct read.
            let listed = provider.list_dir_for("peer", "/photos").unwrap();
            assert!(!listed.iter().any(|entry| entry.name == "link.txt"));
            assert!(
                provider
                    .read_file_for("peer", "/photos/link.txt", 0, 10)
                    .is_err()
            );
        }
        let _ = fs::remove_dir_all(root);
    }
}
