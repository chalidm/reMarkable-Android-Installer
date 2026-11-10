// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! The one seam between the runner and whatever renders it.

use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::Notify;

/// Shared, process-local cancellation signal used by desktop shells.
///
/// Closing the last installer window already terminates the process and its
/// sockets. This flag additionally lets an in-flight download stop cleanly if
/// the desktop runtime keeps the async command alive while it is shutting
/// down. The CLI leaves it unset and retains its existing behavior.
#[derive(Debug, Default)]
struct CancellationState {
    cancelled: AtomicBool,
    notify: Notify,
}

#[derive(Debug, Clone, Default)]
pub struct CancellationFlag(Arc<CancellationState>);

impl CancellationFlag {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
        self.0.notify.notify_waiters();
    }

    pub fn reset(&self) {
        self.0.cancelled.store(false, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// Resolves promptly even when an HTTP body is stalled and produces no
    /// further chunks. Registering the waiter before re-checking the atomic
    /// avoids losing a close event between those two operations.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.0.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepProgress {
    pub index: usize,
    pub total: usize,
    pub title: String,
    /// "running" | "done".
    pub state: &'static str,
    pub detail: String,
    /// 0.0 to 1.0 within this step, when it is measurable.
    pub fraction: Option<f64>,
    /// Weighted 0.0 to 1.0 completion across the complete, immutable plan.
    /// Byte-heavy downloads, backups, writes and verification passes carry
    /// proportionally more weight than quick safety checks.
    pub overall_fraction: f64,
    /// Number of fully completed plan steps. This is deliberately separate
    /// from `index`, which identifies the currently changing row.
    pub completed_steps: usize,
    /// Measured network receive rate for an active artifact download. Zero
    /// means the transfer is temporarily paused while the downloader waits to
    /// reconnect; `None` means the current work is not a network transfer.
    pub bytes_per_second: Option<u64>,
}

/// Implemented by each shell: the Tauri GUI forwards these as window events,
/// the CLI draws them on stderr. Nothing here may fail - progress is advisory
/// and must never be able to abort an install.
pub trait ProgressSink: Send + Sync {
    fn on_step(&self, progress: StepProgress);
    fn on_usage(&self, _signal: crate::usage::UsageSignal) {}
}

#[cfg(test)]
mod tests {
    use super::CancellationFlag;

    #[test]
    fn cancellation_flag_can_be_reused_for_a_new_plan() {
        let flag = CancellationFlag::default();
        let observer = flag.clone();
        assert!(!observer.is_cancelled());
        flag.cancel();
        assert!(observer.is_cancelled());
        flag.reset();
        assert!(!observer.is_cancelled());
    }

    #[tokio::test]
    async fn cancellation_wakes_a_stalled_async_operation() {
        let flag = CancellationFlag::default();
        let observer = flag.clone();
        let waiter = tokio::spawn(async move { observer.cancelled().await });
        tokio::task::yield_now().await;
        flag.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("close cancellation did not wake the waiter")
            .expect("cancellation waiter panicked");
    }
}
