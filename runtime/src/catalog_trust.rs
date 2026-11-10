// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Persistent anti-rollback state for offline-signed release catalogs.
//!
//! The web host is deliberately outside the trust boundary. Once this client
//! has authenticated catalog generation N, a later server response carrying a
//! lower (but otherwise validly signed) generation is rejected. The build's
//! compiled floor protects first use; this file extends that floor over time.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state_lock::StateFileLock;

const STATE_SCHEMA: u32 = 1;
const STATE_NAME: &str = "catalog-trust.json";
const LOCK_NAME: &str = "catalog-trust.lock";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogTrustState {
    schema: u32,
    highest_sequence: u64,
}

#[derive(Debug, Clone)]
pub struct CatalogTrustStore {
    path: PathBuf,
}

impl CatalogTrustStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join(STATE_NAME),
        }
    }

    /// Combine the immutable floor compiled into this installer with the
    /// highest catalog generation this computer has authenticated before.
    pub fn minimum_sequence(&self, compiled_floor: u64) -> Result<u64> {
        if compiled_floor == 0 {
            bail!("compiled catalog sequence floor is zero");
        }
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(compiled_floor)
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", self.path.display()))
            }
        };
        let state: CatalogTrustState = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is invalid", self.path.display()))?;
        if state.schema != STATE_SCHEMA || state.highest_sequence == 0 {
            bail!("{} has invalid trust-state metadata", self.path.display());
        }
        Ok(compiled_floor.max(state.highest_sequence))
    }

    /// Durably advance the local floor. Catalog loading happens before the
    /// device-transaction lock, so this has its own process lock and re-reads
    /// state while holding it. A concurrently verified older catalog must be
    /// reloaded instead of remaining usable after another process advances the
    /// trust floor.
    pub fn record_verified(&self, sequence: u64) -> Result<()> {
        if sequence == 0 {
            bail!("refusing to record catalog sequence zero");
        }
        let parent = self
            .path
            .parent()
            .context("catalog trust path has no parent")?;
        let _lock = StateFileLock::acquire(&parent.join(LOCK_NAME))?;
        let existing = self.minimum_sequence(1)?;
        if self.path.exists() && sequence < existing {
            bail!(
                "catalog trust advanced concurrently to sequence {existing}; reload the release list"
            );
        }
        if self.path.exists() && sequence == existing {
            return Ok(());
        }
        let highest_sequence = sequence.max(existing);
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("computer clock is earlier than the Unix epoch")?
            .as_nanos();
        let temporary = parent.join(format!(
            ".{STATE_NAME}.{}.{}.tmp",
            std::process::id(),
            nonce
        ));
        let state = CatalogTrustState {
            schema: STATE_SCHEMA,
            highest_sequence,
        };
        let mut bytes = serde_json::to_vec_pretty(&state)?;
        bytes.push(b'\n');
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> Result<()> {
            let mut file = options
                .open(&temporary)
                .with_context(|| format!("cannot create {}", temporary.display()))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            atomic_replace(&temporary, &self.path)?;
            sync_parent(parent)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

#[cfg(unix)]
fn atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    std::fs::rename(source, destination).with_context(|| {
        format!(
            "cannot replace catalog trust state {}",
            destination.display()
        )
    })
}

#[cfg(windows)]
fn atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both buffers are valid NUL-terminated UTF-16 for the call.
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error()).context("cannot replace catalog trust state");
    }
    Ok(())
}

#[cfg(unix)]
fn sync_parent(parent: &Path) -> Result<()> {
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(windows)]
fn sync_parent(_parent: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CatalogTrustStore;

    #[test]
    fn sequence_floor_only_advances() {
        let temporary = tempfile::tempdir().unwrap();
        let store = CatalogTrustStore::new(temporary.path());
        assert_eq!(store.minimum_sequence(4).unwrap(), 4);
        store.record_verified(7).unwrap();
        assert_eq!(store.minimum_sequence(4).unwrap(), 7);
        assert!(store.record_verified(5).is_err());
        assert_eq!(store.minimum_sequence(4).unwrap(), 7);
        assert_eq!(store.minimum_sequence(9).unwrap(), 9);
    }

    #[test]
    fn corrupted_rollback_state_fails_closed() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::write(temporary.path().join("catalog-trust.json"), b"{}\n").unwrap();
        let error = CatalogTrustStore::new(temporary.path())
            .minimum_sequence(1)
            .unwrap_err();
        assert!(error.to_string().contains("invalid"));
    }

    #[test]
    fn concurrent_writers_cannot_lower_the_sequence() {
        use std::sync::{Arc, Barrier};

        let temporary = tempfile::tempdir().unwrap();
        let store = CatalogTrustStore::new(temporary.path());
        let barrier = Arc::new(Barrier::new(16));
        let mut workers = Vec::new();
        for sequence in 2..=17 {
            let store = store.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let _ = store.record_verified(sequence);
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(store.minimum_sequence(1).unwrap(), 17);
    }
}
