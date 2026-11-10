// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Persistent trust-on-first-use state for the tablet's SSH server key.
//!
//! The first key observed on the physical USB link is recorded only after the
//! tablet has authenticated and returned a valid inventory. Later connections
//! must present that exact key before any password or private-key proof is
//! sent. A factory reset or a different tablet therefore requires an explicit
//! trust reset by the user.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state_lock::StateFileLock;

const STATE_SCHEMA: u32 = 1;
const STATE_NAME: &str = "tablet-host-trust.json";
const LOCK_NAME: &str = "tablet-host-trust.lock";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostTrustState {
    schema: u32,
    host: String,
    fingerprint: String,
    device_serial_hash: String,
}

#[derive(Debug, Clone)]
pub struct HostKeyTrustStore {
    path: PathBuf,
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b':' | b'-' | b'[' | b']')
        })
}

fn valid_fingerprint(fingerprint: &str) -> bool {
    fingerprint.strip_prefix("SHA256:").is_some_and(|digest| {
        (32..=64).contains(&digest.len())
            && digest.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
            })
    })
}

fn valid_device_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl HostKeyTrustStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join(STATE_NAME),
        }
    }

    fn trusted_state(&self, host: &str) -> Result<Option<HostTrustState>> {
        if !valid_host(host) {
            bail!("refusing an invalid tablet address in SSH trust state");
        }
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", self.path.display()))
            }
        };
        let state: HostTrustState = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is invalid", self.path.display()))?;
        if state.schema != STATE_SCHEMA
            || !valid_host(&state.host)
            || !valid_fingerprint(&state.fingerprint)
            || !valid_device_hash(&state.device_serial_hash)
        {
            bail!("{} has invalid host-trust metadata", self.path.display());
        }
        if state.host != host {
            bail!(
                "SSH trust is already bound to a different tablet address; forget it explicitly before connecting elsewhere"
            );
        }
        Ok(Some(state))
    }

    pub fn trusted_fingerprint(&self, host: &str) -> Result<Option<String>> {
        Ok(self.trusted_state(host)?.map(|state| state.fingerprint))
    }

    pub fn record_verified(
        &self,
        host: &str,
        fingerprint: &str,
        device_serial_hash: &str,
    ) -> Result<()> {
        if !valid_host(host)
            || !valid_fingerprint(fingerprint)
            || !valid_device_hash(device_serial_hash)
        {
            bail!("refusing invalid SSH host-trust metadata");
        }
        let parent = self
            .path
            .parent()
            .context("host-trust path has no parent")?;
        let _lock = StateFileLock::acquire(&parent.join(LOCK_NAME))?;
        if let Some(existing) = self.trusted_state(host)? {
            if existing.fingerprint != fingerprint {
                bail!("the tablet SSH host key changed");
            }
            if existing.device_serial_hash != device_serial_hash.to_ascii_lowercase() {
                bail!("the trusted SSH identity now reports a different physical tablet");
            }
            return Ok(());
        }
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
        let state = HostTrustState {
            schema: STATE_SCHEMA,
            host: host.to_string(),
            fingerprint: fingerprint.to_string(),
            device_serial_hash: device_serial_hash.to_ascii_lowercase(),
        };
        let mut bytes = serde_json::to_vec_pretty(&state)?;
        bytes.push(b'\n');
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("computer clock is earlier than the Unix epoch")?
            .as_nanos();
        let temporary = parent.join(format!(
            ".{STATE_NAME}.{}.{}.tmp",
            std::process::id(),
            nonce
        ));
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

    pub fn forget(&self) -> Result<bool> {
        let parent = self
            .path
            .parent()
            .context("host-trust path has no parent")?;
        let _lock = StateFileLock::acquire(&parent.join(LOCK_NAME))?;
        match std::fs::remove_file(&self.path) {
            Ok(()) => {
                if let Some(parent) = self.path.parent() {
                    sync_parent(parent)?;
                }
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => {
                Err(error).with_context(|| format!("cannot remove {}", self.path.display()))
            }
        }
    }
}

#[cfg(unix)]
fn atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    std::fs::rename(source, destination)
        .with_context(|| format!("cannot replace host-trust state {}", destination.display()))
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
        return Err(std::io::Error::last_os_error()).context("cannot replace host-trust state");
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
    use super::HostKeyTrustStore;

    const FP1: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const FP2: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const DEVICE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER_DEVICE: &str = "1123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn first_verified_key_is_pinned_until_explicitly_forgotten() {
        let temporary = tempfile::tempdir().unwrap();
        let store = HostKeyTrustStore::new(temporary.path());
        assert_eq!(store.trusted_fingerprint("10.11.99.1").unwrap(), None);
        store.record_verified("10.11.99.1", FP1, DEVICE).unwrap();
        assert_eq!(
            store.trusted_fingerprint("10.11.99.1").unwrap(),
            Some(FP1.to_string())
        );
        assert!(store.record_verified("10.11.99.1", FP2, DEVICE).is_err());
        assert!(store
            .record_verified("10.11.99.1", FP1, OTHER_DEVICE)
            .is_err());
        assert!(store
            .trusted_fingerprint("192.0.2.10")
            .unwrap_err()
            .to_string()
            .contains("different tablet address"));
        assert!(store.forget().unwrap());
        store.record_verified("10.11.99.1", FP2, DEVICE).unwrap();
    }

    #[test]
    fn corrupt_trust_state_fails_closed() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::write(temporary.path().join("tablet-host-trust.json"), b"{}\n").unwrap();
        assert!(HostKeyTrustStore::new(temporary.path())
            .trusted_fingerprint("10.11.99.1")
            .is_err());
    }

    #[test]
    fn concurrent_first_use_can_pin_only_one_identity() {
        use std::sync::{Arc, Barrier};

        let temporary = tempfile::tempdir().unwrap();
        let store = HostKeyTrustStore::new(temporary.path());
        let barrier = Arc::new(Barrier::new(2));
        let mut workers = Vec::new();
        for fingerprint in [FP1, FP2] {
            let store = store.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                (
                    fingerprint,
                    store.record_verified("10.11.99.1", fingerprint, DEVICE),
                )
            }));
        }
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(
            results.iter().filter(|(_, result)| result.is_ok()).count(),
            1
        );
        let pinned = store.trusted_fingerprint("10.11.99.1").unwrap().unwrap();
        let winner = results
            .iter()
            .find_map(|(fingerprint, result)| result.is_ok().then_some(*fingerprint))
            .unwrap();
        assert_eq!(pinned, winner);
    }
}
