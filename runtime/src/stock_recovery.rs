// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Read-only readiness polling. SSH can return before stock acknowledges boot.

use anyhow::{bail, Context, Result};
use rm_android_installer_core::{DeviceFacts, Slot};
use std::time::Duration;

use crate::diagnostics::DiagnosticLog;

#[async_trait::async_trait]
pub(crate) trait StockBootProbe: Send {
    async fn stock_inventory(&mut self) -> Result<DeviceFacts>;
}

#[derive(Debug, PartialEq, Eq)]
enum Readiness {
    WaitingForStock,
    WaitingForAcknowledgement(u32),
    Ready,
}

fn readiness(expected: &DeviceFacts, fresh: &DeviceFacts, stock_slot: Slot) -> Result<Readiness> {
    if fresh.serial_hash != expected.serial_hash
        || fresh.model != expected.model
        || fresh.compatible != expected.compatible
        || fresh.mmc_device != expected.mmc_device
        || fresh.root_a_bytes != expected.root_a_bytes
        || fresh.root_b_bytes != expected.root_b_bytes
    {
        bail!("a different tablet or root layout appeared while waiting for stock boot");
    }
    if fresh.running_slot != stock_slot
        || fresh.selected_slot != stock_slot
        || fresh.android_running
    {
        return Ok(Readiness::WaitingForStock);
    }
    if fresh.os_version != expected.os_version
        || fresh.quill_library_sha256 != expected.quill_library_sha256
        || fresh.root_source != stock_slot.root_partition(&fresh.mmc_device)
        || !fresh.root_read_only
        || !fresh.secure_boot_unlocked
        || fresh.root_mounted(fresh.target_slot())
        || fresh.boot_flow != "regular"
    {
        bail!("stock identity or recovery safety state changed while waiting for boot acknowledgement");
    }
    let errors = match stock_slot {
        Slot::A => fresh.root_a_errors,
        Slot::B => fresh.root_b_errors,
    };
    Ok(if errors == 0 {
        Readiness::Ready
    } else {
        Readiness::WaitingForAcknowledgement(errors)
    })
}

/// Poll, never clear, the vendor's acknowledgement counter. Bound the entire
/// wait, including a stalled SSH connection or inventory command. The normal
/// executor safety recheck still runs before any uninstall writes.
pub(crate) async fn wait_for_stock_boot<P: StockBootProbe>(
    probe: &mut P,
    expected: &DeviceFacts,
    stock_slot: Slot,
    initial: Option<DeviceFacts>,
    timeout: Duration,
    diagnostics: Option<&DiagnosticLog>,
) -> Result<DeviceFacts> {
    wait_for_stock_boot_with_progress(
        probe,
        expected,
        stock_slot,
        initial,
        timeout,
        diagnostics,
        None,
    )
    .await
}

pub(crate) async fn wait_for_stock_boot_with_progress<P: StockBootProbe>(
    probe: &mut P,
    expected: &DeviceFacts,
    stock_slot: Slot,
    initial: Option<DeviceFacts>,
    timeout: Duration,
    diagnostics: Option<&DiagnosticLog>,
    on_probe: Option<&(dyn Fn() + Send + Sync)>,
) -> Result<DeviceFacts> {
    let waiting = async {
        let mut initial = initial;
        let mut previous = None;
        loop {
            let snapshot = match initial.take() {
                Some(facts) => Ok(facts),
                None => probe.stock_inventory().await,
            };
            if let Ok(fresh) = snapshot {
                let state = readiness(expected, &fresh, stock_slot)?;
                // Only a validated tablet response is evidence of liveness.
                // UI polling, failed probes and a stuck SSH call are not.
                if let Some(on_probe) = on_probe {
                    on_probe();
                }
                if previous.as_ref() != Some(&state) {
                    if let Some(log) = diagnostics {
                        log.record(
                            "stock_recovery_readiness",
                            serde_json::json!({
                                "stock_slot": stock_slot,
                                "phase": match state {
                                    Readiness::WaitingForStock => "waiting_for_stock",
                                    Readiness::WaitingForAcknowledgement(_) => "waiting_for_boot_acknowledgement",
                                    Readiness::Ready => "ready",
                                },
                                "running_slot_errors": match state {
                                    Readiness::WaitingForAcknowledgement(errors) => Some(errors),
                                    Readiness::Ready => Some(0),
                                    Readiness::WaitingForStock => None,
                                },
                            }),
                        );
                    }
                }
                if state == Readiness::Ready {
                    return Ok(fresh);
                }
                previous = Some(state);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    };
    tokio::time::timeout(timeout, waiting)
        .await
        .context("timed out waiting for stock reMarkable OS to acknowledge a healthy boot; let stock finish starting before trying recovery again")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn stock(slot: Slot, errors: u32) -> DeviceFacts {
        serde_json::from_value(serde_json::json!({
            "model": "reMarkable Chiappa", "compatible": "fsl,imx93",
            "os_version": "3.28.0.172", "kernel_release": "stock-kernel",
            "quill_library_sha256": "1".repeat(64),
            "root_source": slot.root_partition("/dev/mmcblk0"),
            "root_read_only": true, "mmc_device": "/dev/mmcblk0",
            "serial_hash": "2".repeat(64), "running_slot": slot, "selected_slot": slot,
            "root_a_errors": if slot == Slot::A { errors } else { 7 },
            "root_b_errors": if slot == Slot::B { errors } else { 7 },
            "swu_status": 0, "swu_applied": 0, "boot_flow": "regular",
            "secure_boot_unlocked": true, "battery_percent": 100, "battery_charging": true,
            "home_free_bytes": 30_000_000_000u64,
            "root_a_bytes": 4_294_967_296u64, "root_b_bytes": 4_294_967_296u64,
            "root_a_mounted": slot == Slot::A, "root_b_mounted": slot == Slot::B,
            "updater_runtime_masked": false, "android_running": false,
            "auto_update_enabled": false, "xovi_autostart_present": false,
            "xovi_kill_switch": true, "runtime_commands": [],
            "lpgpr_dir": "/sys/devices/platform/lpgpr"
        }))
        .unwrap()
    }

    struct Probe {
        snapshots: VecDeque<Result<DeviceFacts>>,
        calls: usize,
    }

    #[async_trait::async_trait]
    impl StockBootProbe for Probe {
        async fn stock_inventory(&mut self) -> Result<DeviceFacts> {
            self.calls += 1;
            match self.snapshots.pop_front() {
                Some(snapshot) => snapshot,
                None => std::future::pending().await,
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_waits_for_acknowledgement_on_both_slots() {
        for slot in [Slot::A, Slot::B] {
            let initial = stock(slot, 1);
            let mut probe = Probe {
                snapshots: VecDeque::from([Ok(initial.clone()), Ok(stock(slot, 0))]),
                calls: 0,
            };
            let fresh = wait_for_stock_boot(
                &mut probe,
                &initial,
                slot,
                Some(initial.clone()),
                Duration::from_secs(30),
                None,
            )
            .await
            .unwrap();
            assert_eq!(readiness(&initial, &fresh, slot).unwrap(), Readiness::Ready);
            assert_eq!(probe.calls, 2, "must not return on SSH readiness alone");
            assert_eq!(initial.root_a_errors, if slot == Slot::A { 1 } else { 7 });
            assert_eq!(initial.root_b_errors, if slot == Slot::B { 1 } else { 7 });
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_accepts_an_already_acknowledged_boot_without_delay() {
        let initial = stock(Slot::A, 0);
        let mut probe = Probe {
            snapshots: VecDeque::new(),
            calls: 0,
        };
        wait_for_stock_boot(
            &mut probe,
            &initial,
            Slot::A,
            Some(initial.clone()),
            Duration::from_secs(30),
            None,
        )
        .await
        .unwrap();
        assert_eq!(probe.calls, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_waits_through_disconnect_and_the_old_android_slot() {
        let initial = stock(Slot::A, 0);
        let mut android = stock(Slot::B, 0);
        android.android_running = true;
        android.kernel_release = "android-host-kernel".into();
        let mut probe = Probe {
            snapshots: VecDeque::from([
                Err(anyhow::anyhow!("USB unavailable")),
                Ok(android),
                Ok(stock(Slot::A, 1)),
                Ok(initial.clone()),
            ]),
            calls: 0,
        };
        wait_for_stock_boot(
            &mut probe,
            &initial,
            Slot::A,
            None,
            Duration::from_secs(30),
            None,
        )
        .await
        .unwrap();
        assert_eq!(probe.calls, 4);
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_timeout_also_bounds_stalled_ssh() {
        let initial = stock(Slot::A, 1);
        let mut probe = Probe {
            snapshots: VecDeque::new(),
            calls: 0,
        };
        let error = wait_for_stock_boot(
            &mut probe,
            &initial,
            Slot::A,
            Some(initial.clone()),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out waiting for stock"));
        assert_eq!(probe.calls, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_never_treats_a_nonzero_counter_as_healthy_on_timeout() {
        let initial = stock(Slot::A, 1);
        let mut probe = Probe {
            snapshots: vec![initial.clone(); 10].into_iter().map(Ok).collect(),
            calls: 0,
        };
        assert!(wait_for_stock_boot(
            &mut probe,
            &initial,
            Slot::A,
            None,
            Duration::from_secs(10),
            None
        )
        .await
        .is_err());
        assert!(probe.calls > 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_refuses_a_changed_tablet_immediately() {
        let initial = stock(Slot::A, 1);
        let mut other = stock(Slot::A, 0);
        other.serial_hash = "3".repeat(64);
        let mut probe = Probe {
            snapshots: VecDeque::from([Ok(other)]),
            calls: 0,
        };
        let error = wait_for_stock_boot(
            &mut probe,
            &initial,
            Slot::A,
            None,
            Duration::from_secs(30),
            None,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("different tablet"));
        assert_eq!(probe.calls, 1);
    }

    #[test]
    fn stock_recovery_keeps_identity_and_root_safety_checks() {
        let initial = stock(Slot::A, 0);
        let changes: &[fn(&mut DeviceFacts)] = &[
            |f| f.root_a_bytes += 1,
            |f| f.root_source = "/dev/mmcblk0p3".into(),
            |f| f.os_version = "different".into(),
            |f| f.quill_library_sha256 = "4".repeat(64),
            |f| f.root_read_only = false,
            |f| f.secure_boot_unlocked = false,
            |f| f.root_b_mounted = true,
            |f| f.boot_flow = "recovery".into(),
        ];
        for change in changes {
            let mut changed = initial.clone();
            change(&mut changed);
            assert!(readiness(&initial, &changed, Slot::A).is_err());
        }
        let mut unaligned = initial.clone();
        unaligned.selected_slot = Slot::B;
        assert_eq!(
            readiness(&initial, &unaligned, Slot::A).unwrap(),
            Readiness::WaitingForStock
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stock_recovery_progress_only_counts_validated_tablet_responses() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let initial = stock(Slot::A, 1);
        let responses = AtomicUsize::new(0);
        let mut probe = Probe {
            snapshots: VecDeque::from([
                Err(anyhow::anyhow!("USB unavailable")),
                Ok(initial.clone()),
            ]),
            calls: 0,
        };
        let error = wait_for_stock_boot_with_progress(
            &mut probe,
            &initial,
            Slot::A,
            None,
            Duration::from_secs(10),
            None,
            Some(&|| {
                responses.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert_eq!(responses.load(Ordering::Relaxed), 1);
        assert_eq!(
            probe.calls, 3,
            "failed and stalled probes must not report progress"
        );
    }
}
