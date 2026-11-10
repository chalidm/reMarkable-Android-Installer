// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Bounded, read-only status refresh after an executor has completed its plan.
//! This never repeats a write, reboots, or creates temporary authentication.

use anyhow::{anyhow, Result};
use std::time::Duration;

use crate::{Device, DiagnosticLog};

const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

#[async_trait::async_trait]
pub trait FinalInventoryProbe: Send {
    type Snapshot: Send;
    async fn final_inventory(&mut self, fresh_connection: bool) -> Result<Self::Snapshot>;
}

#[async_trait::async_trait]
impl FinalInventoryProbe for Device {
    type Snapshot = rm_android_installer_core::DeviceFacts;

    async fn final_inventory(&mut self, fresh_connection: bool) -> Result<Self::Snapshot> {
        if fresh_connection {
            // Uses the existing host-key pin and original credentials. The
            // executor has already removed its temporary reboot key.
            self.reconnect().await?;
        }
        let output = self
            .exec(rm_android_installer_core::INVENTORY_SCRIPT)
            .await?;
        Self::Snapshot::parse(output.ok()?).map_err(|error| anyhow!(error.to_string()))
    }
}

pub async fn refresh<P: FinalInventoryProbe>(
    probe: &mut P,
    diagnostics: Option<&DiagnosticLog>,
) -> Result<P::Snapshot> {
    let mut last_error = anyhow!("final tablet status is unavailable");
    for attempt in 1..=2 {
        let fresh_connection = attempt > 1;
        if let Some(log) = diagnostics {
            log.record(
                "post_operation_inventory_attempt",
                serde_json::json!({
                    "attempt": attempt, "fresh_ssh_session": fresh_connection,
                    "timeout_seconds": ATTEMPT_TIMEOUT.as_secs(),
                }),
            );
        }
        // Reconnection and inventory share the second attempt's deadline.
        let result = tokio::time::timeout(ATTEMPT_TIMEOUT, probe.final_inventory(fresh_connection))
            .await
            .map_err(|_| {
                anyhow!("final tablet status attempt {attempt} timed out after 15 seconds")
            })
            .and_then(|result| result);
        match result {
            Ok(snapshot) => return Ok(snapshot),
            Err(error) => {
                if let Some(log) = diagnostics {
                    log.record(
                        "post_operation_inventory_attempt_failed",
                        serde_json::json!({
                            "attempt": attempt, "error": format!("{error:#}"),
                        }),
                    );
                }
                last_error = error;
            }
        }
    }
    Err(last_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Probe {
        results: VecDeque<Option<Result<u8>>>,
        calls: Vec<bool>,
    }

    #[async_trait::async_trait]
    impl FinalInventoryProbe for Probe {
        type Snapshot = u8;
        async fn final_inventory(&mut self, fresh: bool) -> Result<u8> {
            self.calls.push(fresh);
            match self.results.pop_front().expect("unexpected extra probe") {
                Some(result) => result,
                None => std::future::pending().await,
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_connection_does_not_reauthenticate() {
        let mut probe = Probe {
            results: [Some(Ok(7))].into(),
            calls: vec![],
        };
        assert_eq!(refresh(&mut probe, None).await.unwrap(), 7);
        assert_eq!(probe.calls, [false]);
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_inventory_retries_on_a_fresh_connection() {
        let mut probe = Probe {
            results: [None, Some(Ok(7))].into(),
            calls: vec![],
        };
        assert_eq!(refresh(&mut probe, None).await.unwrap(), 7);
        assert_eq!(probe.calls, [false, true]);
    }

    #[tokio::test(start_paused = true)]
    async fn closed_connection_retries_but_authentication_failure_is_bounded() {
        let mut probe = Probe {
            results: [
                Some(Err(anyhow!("connection closed"))),
                Some(Err(anyhow!("authentication rejected"))),
            ]
            .into(),
            calls: vec![],
        };
        assert!(refresh(&mut probe, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("authentication rejected"));
        assert_eq!(probe.calls, [false, true]);
    }

    #[tokio::test(start_paused = true)]
    async fn inventory_and_reconnect_hangs_cannot_exceed_total_deadline() {
        let mut probe = Probe {
            results: [None, None].into(),
            calls: vec![],
        };
        let start = tokio::time::Instant::now();
        assert!(refresh(&mut probe, None).await.is_err());
        assert_eq!(start.elapsed(), Duration::from_secs(30));
        assert_eq!(probe.calls, [false, true]);
    }
}
