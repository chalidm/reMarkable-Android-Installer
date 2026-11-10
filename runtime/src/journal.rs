// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Durable transaction state for interrupted installer runs.
//!
//! The journal is intentionally small and contains no credentials or device
//! documents. Its critical guarantee is ordering: `root_mutation_started` is
//! synced before composition or restore begins, so a killed process cannot
//! make the next run silently assume the inactive root is pristine.

use anyhow::{bail, Context, Result};
use rm_android_installer_core as core;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::diagnostics::unix_millis;

pub const JOURNAL_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionStatus {
    Running,
    Failed,
    Complete,
    ResolvedByRestore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionJournal {
    pub schema: u32,
    pub session_id: String,
    pub plan_kind: core::PlanKind,
    /// Only a prefix of the already-hashed eMMC CID. Enough to find the right
    /// recovery record without exposing a stable full-device identifier.
    pub device_id: String,
    pub base_os: String,
    pub running_slot: core::Slot,
    pub target_slot: core::Slot,
    pub status: TransactionStatus,
    pub current_step: Option<usize>,
    pub current_title: Option<String>,
    pub completed_steps: usize,
    pub root_mutation_started: bool,
    pub primary_backup_set: Option<PathBuf>,
    pub started_unix_ms: u128,
    pub updated_unix_ms: u128,
    pub resolution_session: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRecovery {
    pub session_id: String,
    pub device_id: String,
    pub base_os: String,
    pub target_slot: core::Slot,
    pub primary_backup_set: Option<PathBuf>,
    pub current_title: Option<String>,
    pub status: TransactionStatus,
    pub updated_unix_ms: u128,
}

pub struct JournalStore {
    directory: PathBuf,
    lock_path: PathBuf,
}

/// Held for the full executor run. The operating-system lock is released even
/// if the process unwinds; the file itself remains as a harmless stable lock
/// target and contains no device information.
pub struct InstallerLock {
    file: std::fs::File,
}

impl Drop for InstallerLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn harden_directory(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("cannot create transaction directory {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn harden_file(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(unix)]
fn atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    std::fs::rename(source, destination).with_context(|| {
        format!(
            "cannot atomically replace transaction journal {}",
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

    let destination_display = destination.display().to_string();
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both paths are NUL-terminated UTF-16 buffers that remain alive
    // for the duration of the call. MOVEFILE_WRITE_THROUGH asks Windows to
    // durably complete the replacement before reporting success.
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| {
            format!("cannot atomically replace transaction journal {destination_display}")
        });
    }
    Ok(())
}

impl JournalStore {
    pub fn new(state_dir: &Path) -> Result<Self> {
        let directory = state_dir.join("transactions");
        harden_directory(&directory)?;
        Ok(Self {
            directory,
            lock_path: state_dir.join("installer.lock"),
        })
    }

    pub fn acquire_lock(&self) -> Result<InstallerLock> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&self.lock_path)
            .with_context(|| format!("cannot open installer lock {}", self.lock_path.display()))?;
        file.try_lock().with_context(|| {
            "another installer or recovery operation is already running from this state directory"
        })?;
        Ok(InstallerLock { file })
    }

    pub fn path_for(&self, session_id: &str) -> PathBuf {
        let safe: String = session_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        self.directory.join(format!("transaction-{safe}.json"))
    }

    pub fn start(
        &self,
        session_id: &str,
        plan: &core::Plan,
        facts: &core::DeviceFacts,
        primary_backup_set: Option<PathBuf>,
    ) -> Result<TransactionJournal> {
        let now = unix_millis();
        let journal = TransactionJournal {
            schema: JOURNAL_SCHEMA,
            session_id: session_id.to_string(),
            plan_kind: plan.kind,
            device_id: facts.serial_hash.chars().take(12).collect(),
            base_os: facts.os_version.clone(),
            running_slot: facts.running_slot,
            target_slot: facts.target_slot(),
            status: TransactionStatus::Running,
            current_step: None,
            current_title: None,
            completed_steps: 0,
            root_mutation_started: false,
            primary_backup_set,
            started_unix_ms: now,
            updated_unix_ms: now,
            resolution_session: None,
        };
        self.save(&journal)?;
        Ok(journal)
    }

    pub fn save(&self, journal: &TransactionJournal) -> Result<()> {
        let destination = self.path_for(&journal.session_id);
        let temporary = destination.with_extension("json.partial");
        let mut bytes = serde_json::to_vec_pretty(journal)?;
        bytes.push(b'\n');
        if temporary.exists() {
            std::fs::remove_file(&temporary).with_context(|| {
                format!(
                    "cannot remove stale transaction journal {}",
                    temporary.display()
                )
            })?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).with_context(|| {
            format!("cannot create transaction journal {}", temporary.display())
        })?;
        file.write_all(&bytes)
            .with_context(|| format!("cannot write transaction journal {}", temporary.display()))?;
        file.sync_all()
            .with_context(|| format!("cannot sync transaction journal {}", temporary.display()))?;
        drop(file);
        harden_file(&temporary)?;
        atomic_replace(&temporary, &destination)?;
        harden_file(&destination)?;
        if let Some(parent) = destination.parent() {
            if let Ok(directory) = std::fs::File::open(parent) {
                let _ = directory.sync_all();
            }
        }
        Ok(())
    }

    fn journals(&self) -> Result<Vec<(PathBuf, TransactionJournal)>> {
        let entries = std::fs::read_dir(&self.directory).with_context(|| {
            format!(
                "cannot inspect transaction directory {}",
                self.directory.display()
            )
        })?;
        let mut journals = Vec::new();
        for entry in entries {
            let entry = entry.with_context(|| {
                format!(
                    "cannot inspect an entry in transaction directory {}",
                    self.directory.display()
                )
            })?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if !entry
                .file_type()
                .with_context(|| format!("cannot inspect transaction journal {}", path.display()))?
                .is_file()
            {
                bail!(
                    "transaction journal {} is not a regular file; refusing to infer that recovery is unnecessary",
                    path.display()
                );
            }
            let bytes = std::fs::read(&path)
                .with_context(|| format!("cannot read transaction journal {}", path.display()))?;
            let journal: TransactionJournal = serde_json::from_slice(&bytes)
                .with_context(|| format!("transaction journal {} is malformed", path.display()))?;
            if journal.schema != JOURNAL_SCHEMA {
                bail!(
                    "transaction journal {} uses unsupported schema {}; refusing to infer that recovery is unnecessary",
                    path.display(),
                    journal.schema
                );
            }
            journals.push((path, journal));
        }
        Ok(journals)
    }

    pub fn latest_pending(&self, device_id: Option<&str>) -> Result<Option<PendingRecovery>> {
        Ok(self
            .journals()?
            .into_iter()
            .map(|(_, journal)| journal)
            .filter(|journal| {
                journal.root_mutation_started
                    && matches!(
                        journal.status,
                        TransactionStatus::Running | TransactionStatus::Failed
                    )
                    && device_id
                        .map(|wanted| journal.device_id == wanted)
                        .unwrap_or(true)
            })
            .max_by_key(|journal| journal.updated_unix_ms)
            .map(|journal| PendingRecovery {
                session_id: journal.session_id,
                device_id: journal.device_id,
                base_os: journal.base_os,
                target_slot: journal.target_slot,
                primary_backup_set: journal.primary_backup_set,
                current_title: journal.current_title,
                status: journal.status,
                updated_unix_ms: journal.updated_unix_ms,
            }))
    }

    pub fn resolve_pending(&self, device_id: &str, resolution_session: &str) -> Result<()> {
        for (_, mut journal) in self.journals()? {
            if journal.device_id == device_id
                && journal.root_mutation_started
                && matches!(
                    journal.status,
                    TransactionStatus::Running | TransactionStatus::Failed
                )
            {
                journal.status = TransactionStatus::ResolvedByRestore;
                journal.updated_unix_ms = unix_millis();
                journal.resolution_session = Some(resolution_session.to_string());
                self.save(&journal)?;
            }
        }
        Ok(())
    }
}

impl TransactionJournal {
    pub fn begin_step(&mut self, index: usize, title: String, root_mutation: bool) {
        self.current_step = Some(index);
        self.current_title = Some(title);
        self.root_mutation_started |= root_mutation;
        self.updated_unix_ms = unix_millis();
    }

    pub fn finish_step(&mut self, completed_steps: usize) {
        self.completed_steps = completed_steps;
        self.updated_unix_ms = unix_millis();
    }

    pub fn fail(&mut self) {
        self.status = TransactionStatus::Failed;
        self.updated_unix_ms = unix_millis();
    }

    pub fn complete(&mut self) {
        self.status = TransactionStatus::Complete;
        self.current_step = None;
        self.current_title = None;
        self.updated_unix_ms = unix_millis();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> core::DeviceFacts {
        serde_json::from_value(serde_json::json!({
            "model": "reMarkable Ferrari", "compatible": "fsl,imx8mm",
            "os_version": "3.28.0.164", "kernel_release": "kernel",
            "quill_library_sha256": "1".repeat(64), "root_source": "/dev/mmcblk0p3",
            "root_read_only": true, "mmc_device": "/dev/mmcblk0",
            "serial_hash": "2".repeat(64), "running_slot": "b", "selected_slot": "b",
            "root_a_errors": 0, "root_b_errors": 0, "swu_status": 0, "swu_applied": 0,
            "boot_flow": "regular", "secure_boot_unlocked": true, "battery_percent": 90,
            "battery_charging": false, "home_free_bytes": 20000000000u64,
            "root_a_bytes": 4294967296u64, "root_b_bytes": 4294967296u64,
            "root_a_mounted": false, "root_b_mounted": true,
            "updater_runtime_masked": true, "android_running": false,
            "auto_update_enabled": false, "xovi_autostart_present": false,
            "xovi_kill_switch": true, "runtime_commands": [], "lpgpr_dir": "/sys/devices/platform/lpgpr"
        }))
        .unwrap()
    }

    #[test]
    fn a_root_mutation_survives_process_loss_as_pending_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let store = JournalStore::new(temp.path()).unwrap();
        let facts = facts();
        let primary = temp.path().join("recorded-backup");
        std::fs::create_dir(&primary).unwrap();
        let plan = core::restore_plan(&facts, primary.clone());
        let mut journal = store
            .start("session", &plan, &facts, Some(primary.clone()))
            .unwrap();
        journal.begin_step(3, "Restore stock".into(), true);
        store.save(&journal).unwrap();
        let pending = store.latest_pending(Some("222222222222")).unwrap().unwrap();
        assert_eq!(pending.target_slot, core::Slot::A);
        assert_eq!(
            pending.primary_backup_set.as_deref(),
            Some(primary.as_path())
        );
        let serialized = serde_json::to_value(&pending).unwrap();
        assert_eq!(
            serialized["primaryBackupSet"],
            primary.to_string_lossy().as_ref()
        );
        store.resolve_pending("222222222222", "recovery").unwrap();
        assert!(store
            .latest_pending(Some("222222222222"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn only_one_executor_can_hold_a_state_directory() {
        let temp = tempfile::tempdir().unwrap();
        let first = JournalStore::new(temp.path()).unwrap();
        let second = JournalStore::new(temp.path()).unwrap();
        let held = first.acquire_lock().unwrap();
        assert!(second.acquire_lock().is_err());
        drop(held);
        assert!(second.acquire_lock().is_ok());
    }

    #[test]
    fn a_corrupt_or_unknown_journal_fails_closed() {
        let temp = tempfile::tempdir().unwrap();
        let store = JournalStore::new(temp.path()).unwrap();
        std::fs::write(
            store.directory.join("transaction-damaged.json"),
            b"{not-json}\n",
        )
        .unwrap();
        assert!(store.latest_pending(None).is_err());

        std::fs::write(
            store.directory.join("transaction-damaged.json"),
            serde_json::to_vec(&serde_json::json!({ "schema": JOURNAL_SCHEMA + 1 })).unwrap(),
        )
        .unwrap();
        assert!(store.latest_pending(None).is_err());
    }
}
