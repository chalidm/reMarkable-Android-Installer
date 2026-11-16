// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Transport and execution for the installer.
//!
//! `core` decides *what* may happen to a tablet; this crate is *how*: an SSH
//! session, verified downloads, and a runner that performs exactly the
//! [`rm_android_installer_core::Step`]s of a plan, in order. It knows nothing
//! about windows or terminals - shells implement [`ProgressSink`] and render.

#[cfg(all(test, target_os = "linux"))]
mod android_storage_tests;
#[cfg(all(test, target_os = "linux"))]
mod boot_transaction_tests;
pub mod catalog_trust;
mod command_progress;
pub mod device;
pub mod diagnostics;
pub mod digest;
pub mod executor;
pub mod host_sleep;
pub mod host_trust;
pub mod journal;
pub mod network;
pub mod post_operation;
pub mod progress;
mod state_lock;
mod stock_recovery;
pub mod storage;
pub mod usage;
pub mod workspace;

pub use catalog_trust::CatalogTrustStore;
pub use device::{Auth, Device, DeviceTransport, Output, DEFAULT_HOST};
pub use diagnostics::{latest_log, DiagnosticLog};
pub use digest::{sha256_bytes, sha256_file, sha256_file_with_progress};
pub use executor::Executor;
pub use host_sleep::HostSleepGuard;
pub use host_trust::HostKeyTrustStore;
pub use journal::{JournalStore, PendingRecovery, TransactionJournal, TransactionStatus};
pub use network::{download_https_text, verify_live_test_artifact};
pub use progress::{CancellationFlag, ProgressSink, StepProgress};
pub use storage::validate_install_storage;
pub use workspace::InstallationWorkspace;
