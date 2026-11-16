// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Ordered, serializable installation plans.
//!
//! A plan is deliberately narrower than an arbitrary shell session. It can
//! back up the inactive stock root, prepare stock, compose and verify only the
//! inactive root, install pinned runtime assets, and select Android through a
//! rollback-protected persistent-boot transaction.
//!
//! The Android host is the running stock userspace plus this project's payload.
//! After preserving the original inactive root in a verified user-selected backup,
//! installation clones the read-only running stock root directly onto the
//! inactive slot and composes there. A
//! prebuilt whole-root image would redistribute the vendor's userspace; using
//! the tablet's own stock root avoids that while also handling an inactive slot
//! left on an older stock release or by an earlier Android installation.

use crate::facts::{DeviceFacts, Slot};
use crate::manifest::{Release, DEFAULT_RUNTIME_CHANNEL};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Shown before the installer connects or reads credentials.
pub const INITIAL_RISK_NOTICE: &str = "This is experimental, unofficial software. Installation can fail, damage the tablet, or cause data loss. Usage counts are included: installation starts and outcomes, slot switches, Android launches, and builds downloaded or installed. By continuing, you accept the device risks, take responsibility for your tablet and data, and agree to these usage counts.";
/// Shown again immediately before a plan that changes tablet state starts.
pub const WRITE_RISK_NOTICE: &str = "The next phase writes files and boot state on the tablet, including the inactive system partition. A power, cable, software, or hardware failure can make recovery necessary. By continuing, you accept the risk and full responsibility for the result.";
/// The shells turn deliberate acknowledgement into this fixed value; the
/// executor checks it independently before the first state-changing op.
pub const WRITE_RISK_ACKNOWLEDGEMENT: &str = "I-ACCEPT-FULL-RESPONSIBILITY-FOR-DEVICE-WRITES";

/// Whether recovery only repairs the spare stock slot or also removes the
/// Android runtime stored under `/home`. App data is a separate, explicit
/// choice because deleting it is irreversible and is never required to make
/// the tablet boot stock safely again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAction {
    RestoreOnly,
    UninstallKeepData,
    UninstallDeleteData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebindRequirements {
    pub required_home_bytes: u64,
    pub prepared_stock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// Re-read every fact and re-evaluate safety gates. Repeated immediately
    /// before each major device phase so a long download cannot stale-bind it.
    Rebind {
        expected: Box<DeviceFacts>,
        requirements: RebindRequirements,
    },
    Download {
        artifact: String,
        url: String,
        sha256: String,
        size_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_path: Option<PathBuf>,
    },
    /// Save the original inactive root in the backup destination the user
    /// chose. The executor writes a bound inventory and checksum sidecar.
    BackupSlot {
        slot: Slot,
        partition: String,
        size_bytes: u64,
    },
    /// Validate the selected backup before a byte is streamed back to the
    /// tablet.
    VerifyRestoreBackup {
        slot: Slot,
        primary_set: PathBuf,
        expected: Box<DeviceFacts>,
        size_bytes: u64,
    },
    /// Clone the immutable running stock root directly to the inactive root.
    /// Both paths and slots are explicit so safety checks can prove the source
    /// is the running slot and the only write target is the inactive slot.
    CloneStockRoot {
        source_slot: Slot,
        target_slot: Slot,
        source_partition: String,
        target_partition: String,
        size_bytes: u64,
    },
    /// Hash both roots after the clone and require byte-for-byte equality.
    VerifyClonedRoot {
        source_slot: Slot,
        target_slot: Slot,
        source_partition: String,
        target_partition: String,
        size_bytes: u64,
    },
    /// Write only the currently inactive root from an already verified backup
    /// artifact. `source_slot` is explicit because install/uninstall seed it
    /// from the current stock slot, while exact recovery restores its original
    /// per-slot image. The running stock root remains the recovery anchor.
    RestoreInactiveRoot {
        slot: Slot,
        source_slot: Slot,
        partition: String,
        backup_artifact: String,
        size_bytes: u64,
    },
    /// Hash the restored partition on the tablet and compare it with the local
    /// backup. Kept separate from the stream so no successful write can omit
    /// its read-back gate.
    VerifyRestoredRoot {
        slot: Slot,
        source_slot: Slot,
        partition: String,
        backup_artifact: String,
        size_bytes: u64,
    },
    /// Persistently disable automatic updates and Xovi autostart, cancel the
    /// narrowly supported OTA state, and runtime-mask update services.
    PrepareStock {
        mmc_device: String,
        stock_slot: Slot,
    },
    /// Prove the inactive root has exactly the stock files this payload was
    /// reviewed against. The first check happens before filesystem repair;
    /// the second proves that repair did not alter the reviewed baseline.
    VerifyInactiveRoot {
        slot: Slot,
        partition: String,
        base_os: String,
        kernel_release: String,
        quill_sha256: String,
        writers_artifact: String,
        writers_sha256: String,
    },
    /// Repair the offline ext4 metadata on the freshly cloned inactive root.
    /// Stock runs through a read-only verified mapping and its raw journal is
    /// not necessarily mountable read-write; Android composition requires a
    /// clean raw filesystem. This is an explicit, recoverable root mutation.
    NormalizeInactiveFilesystem {
        slot: Slot,
        partition: String,
    },
    /// Run a non-writing ext4 check after normalization. Kept separate so a
    /// successful repair can never proceed without its verification gate.
    VerifyInactiveFilesystem {
        slot: Slot,
        partition: String,
    },
    /// Mask the stock boot writers, unpack the host payload, write
    /// `device.env`, and move unit enablement from Xochitl to the Android
    /// host. Any error unmounts safely, but the slot may then contain a partial
    /// composition; the durable transaction journal directs the user to the
    /// verified restore plan before another install is attempted.
    ComposeAndroidRoot {
        slot: Slot,
        partition: String,
        payload_artifact: String,
        payload_sha256: String,
        writers_artifact: String,
        writers_sha256: String,
        device_env: BTreeMap<String, String>,
        /// Stated by the release rather than compiled in, so a payload that
        /// gains or loses a service does not need a new installer.
        enabled_units: Vec<String>,
        /// Stock units this release's stock base adds to the fixed mask set.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        android_slot_masks: Vec<String>,
    },
    /// Re-mount read-only and check every file the payload placed, plus unit
    /// enablement and `device.env`. Per-file digests are what replaces the
    /// whole-image read-back hash that writing a sealed image used to give.
    VerifyComposedRoot {
        slot: Slot,
        partition: String,
        payload_artifact: String,
        payload_sha256: String,
        enabled_units: Vec<String>,
        required_paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        android_slot_masks: Vec<String>,
    },
    /// Prove that the inactive slot is the complete Android installation from
    /// one signed release. This is the boot-only flow's trust boundary: the
    /// host payload is checked file-by-file, the release/device mapping is
    /// exact, and both immutable runtime layers are hashed before boot state
    /// can change. The slot is mounted read-only with journal replay disabled.
    VerifyInstalledAndroid {
        slot: Slot,
        partition: String,
        base_os: String,
        kernel_release: String,
        quill_sha256: String,
        payload_manifest: String,
        payload_permissions: String,
        slotctl_sha256: String,
        enabled_units: Vec<String>,
        required_paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        android_slot_masks: Vec<String>,
        device_env: BTreeMap<String, String>,
        runtime_channel: String,
        runtime_rootfs_sha256: String,
        runtime_overlay_sha256: String,
        data_bytes: u64,
    },
    /// Settle Android userdata left by an earlier installation before anything
    /// is downloaded or written to a root. A file whose last session ended
    /// without a clean shutdown is repaired the way the Android host repairs
    /// it before every mount, then verified and kept. A file that cannot be
    /// repaired stops the plan here, with the tablet otherwise untouched.
    /// `replace` is the user's separate irreversible choice to remove that
    /// file so the installation starts with fresh storage.
    SettleExistingAndroidStorage {
        destination: String,
        size_bytes: u64,
        replace: bool,
    },
    /// Create the Android userdata filesystem on the tablet. The seed image is
    /// an empty ext4 and nothing else, so making it here is identical to
    /// transferring eight gigabytes of zeroes. A file that already exists is
    /// settled exactly as in `SettleExistingAndroidStorage`.
    CreateAndroidStorage {
        destination: String,
        size_bytes: u64,
        label: String,
    },
    /// Remove only this project's immutable Android runtime files after the
    /// stock root has been restored and read back. Userdata is retained unless
    /// the user made the separate irreversible choice to delete it.
    RemoveAndroidRuntime {
        runtime_root: String,
        delete_user_data: bool,
    },
    /// Undo only stock-policy changes this installer can prove it owns. The
    /// original AutoUpdate value is restored without replacing unrelated
    /// Xochitl settings; an Xovi kill switch is removed only when an ownership
    /// marker proves this installer created it.
    RestoreStockPolicy,
    StageSlotTool {
        artifact: String,
        destination: String,
        sha256: String,
    },
    InstallRuntimeAsset {
        artifact: String,
        destination: String,
        sha256: String,
    },
    /// Selector change and reboot form one remote transaction. Traps restore
    /// stock on error/signal and a watchdog restores it if reboot stalls. A
    /// successful Android boot keeps this slot selected for later power-ons;
    /// the first boot gets one fail-closed attempt, then Android clears the
    /// vendor counter so it remains the automatic stock fallback thereafter.
    BootAndroid {
        device_family: String,
        mmc_device: String,
        stock_slot: Slot,
        android_slot: Slot,
        slotctl_sha256: String,
        timeout_s: u32,
    },
    ConfirmAndroidHealthy {
        android_slot: Slot,
        timeout_s: u32,
    },
    UnmaskUpdater,
}

impl Step {
    /// Every step whose resulting remote operation can change tablet state,
    /// not merely the partition and selector writes.
    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Step::PrepareStock { .. }
                | Step::NormalizeInactiveFilesystem { .. }
                | Step::ComposeAndroidRoot { .. }
                | Step::CloneStockRoot { .. }
                | Step::RestoreInactiveRoot { .. }
                | Step::StageSlotTool { .. }
                | Step::InstallRuntimeAsset { .. }
                | Step::SettleExistingAndroidStorage { .. }
                | Step::CreateAndroidStorage { .. }
                | Step::RemoveAndroidRuntime { .. }
                | Step::RestoreStockPolicy
                | Step::BootAndroid { .. }
                | Step::UnmaskUpdater
        )
    }

    pub fn title(&self) -> String {
        match self {
            Step::Rebind { .. } => "Re-check the tablet and safety gates".into(),
            Step::Download {
                artifact,
                local_path,
                ..
            } => match local_path {
                Some(_) => format!("Check {artifact}"),
                None => format!("Download {artifact}"),
            },
            Step::BackupSlot { slot, .. } => {
                format!("Back up inactive stock slot {}", slot.as_str())
            }
            Step::VerifyRestoreBackup { slot, .. } => {
                format!("Verify backup for slot {}", slot.as_str())
            }
            Step::CloneStockRoot {
                source_slot,
                target_slot,
                ..
            } => format!(
                "Clone stock slot {} to inactive slot {}",
                source_slot.as_str(),
                target_slot.as_str()
            ),
            Step::VerifyClonedRoot {
                source_slot,
                target_slot,
                ..
            } => format!(
                "Verify slot {} matches stock slot {}",
                target_slot.as_str(),
                source_slot.as_str()
            ),
            Step::RestoreInactiveRoot {
                slot, source_slot, ..
            } if slot != source_slot => format!(
                "Seed slot {} from current stock slot {}",
                slot.as_str(),
                source_slot.as_str()
            ),
            Step::RestoreInactiveRoot { slot, .. } => {
                format!("Restore original slot {}", slot.as_str())
            }
            Step::VerifyRestoredRoot {
                slot, source_slot, ..
            } if slot != source_slot => format!("Read back seeded slot {}", slot.as_str()),
            Step::VerifyRestoredRoot { slot, .. } => {
                format!("Read back restored slot {}", slot.as_str())
            }
            Step::PrepareStock { .. } => "Prepare stock update safety".into(),
            Step::VerifyInactiveRoot { slot, .. } => {
                format!("Check stock baseline on slot {}", slot.as_str())
            }
            Step::NormalizeInactiveFilesystem { slot, .. } => {
                format!("Prepare slot {} filesystem", slot.as_str())
            }
            Step::VerifyInactiveFilesystem { slot, .. } => {
                format!("Verify slot {} filesystem", slot.as_str())
            }
            Step::ComposeAndroidRoot { slot, .. } => {
                format!("Build Android on slot {}", slot.as_str())
            }
            Step::VerifyComposedRoot { slot, .. } => format!("Verify slot {}", slot.as_str()),
            Step::VerifyInstalledAndroid { slot, .. } => {
                format!("Verify installed Android on slot {}", slot.as_str())
            }
            Step::SettleExistingAndroidStorage { replace, .. } => {
                if *replace {
                    "Remove existing Android app data".into()
                } else {
                    "Check existing Android app data".into()
                }
            }
            Step::CreateAndroidStorage { .. } => "Prepare Android storage".into(),
            Step::RemoveAndroidRuntime {
                delete_user_data, ..
            } => {
                if *delete_user_data {
                    "Remove Android runtime and app data".into()
                } else {
                    "Remove Android runtime and keep app data".into()
                }
            }
            Step::RestoreStockPolicy => "Restore normal stock update settings".into(),
            Step::StageSlotTool { .. } => "Prepare the slot tool".into(),
            Step::InstallRuntimeAsset { artifact, .. } => format!("Install {artifact}"),
            Step::BootAndroid { android_slot, .. } => {
                format!(
                    "Make Android slot {} the default and boot it",
                    android_slot.as_str()
                )
            }
            Step::ConfirmAndroidHealthy { .. } => "Confirm Android is healthy".into(),
            Step::UnmaskUpdater => "Re-enable stock updates".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub kind: PlanKind,
    pub steps: Vec<Step>,
    pub confirmation: String,
    pub summary: String,
    /// Follow-up instructions are not executable steps and must never count
    /// towards completed work. Shells retain them after preparation finishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock_update: Option<StockUpdateGuide>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockUpdateGuide {
    pub required_os: String,
    pub instructions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    Install,
    BootAndroid,
    UpdateStock,
    Restore,
    Uninstall,
}

fn confirmation_token(kind: PlanKind, facts: &DeviceFacts, slot: Slot) -> String {
    let verb = match kind {
        PlanKind::Install => "install",
        PlanKind::BootAndroid => "boot-android",
        PlanKind::UpdateStock => "update",
        PlanKind::Restore => "restore",
        PlanKind::Uninstall => "uninstall",
    };
    let identity: String = facts.serial_hash.chars().take(10).collect();
    format!("{verb}:{identity}:slot-{}", slot.as_str())
}

const RUNTIME_ROOT: &str = "/home/root/.local/share/remarkable-android";
/// Matches `scripts/create-data-image.sh`, so a filesystem made on the tablet
/// is indistinguishable from the seed image that used to be uploaded.
pub const ANDROID_DATA_LABEL: &str = "RM_ANDROID_DATA";

/// `/etc/remarkable-android/device.env`, which device-side scripts read. The
/// release carries values fixed at build time; the device/slot mapping and
/// signed release identity are added here so a later boot-only action can
/// identify and then verify exactly what was installed.
fn device_env(facts: &DeviceFacts, release: &Release, target: Slot) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = release.device_env.clone();
    env.insert("RM_DEVICE_FAMILY".into(), release.device.clone());
    env.insert("RM_MMC_DEVICE".into(), facts.mmc_device.clone());
    env.insert(
        "RM_ROOT_STATE_SYSFS".into(),
        format!("{}/root_part", facts.lpgpr_dir),
    );
    env.insert("RM_STOCK_SLOT".into(), facts.running_slot.as_str().into());
    env.insert(
        "RM_STOCK_KERNEL_RELEASE".into(),
        facts.kernel_release.clone(),
    );
    env.insert("RM_ANDROID_SLOT".into(), target.as_str().into());
    env.insert("RM_ANDROID_RELEASE_ID".into(), release.id.clone());
    env
}

#[derive(Clone, Copy)]
enum InstallTargetIdentity {
    /// Nothing has written the inactive root yet; it must still match the
    /// read-only preflight inventory that the user reviewed.
    Preflight,
    /// The installer has replaced the inactive root with a verified stock
    /// clone, so any previous Android marker must now be absent.
    StockClone,
    /// Composition completed; inventory must discover precisely the release
    /// and A/B mapping this plan just installed.
    InstalledRelease,
}

fn rebind(
    facts: &DeviceFacts,
    release: &Release,
    prepared_stock: bool,
    target_identity: InstallTargetIdentity,
) -> Step {
    let mut expected = facts.clone();
    match target_identity {
        InstallTargetIdentity::Preflight => {}
        InstallTargetIdentity::StockClone => {
            expected.inactive_android_present = false;
            expected.inactive_android_os_version.clear();
            expected.inactive_android_quill_sha256.clear();
            expected.inactive_android_runtime_channel.clear();
            expected.inactive_android_release_id.clear();
            expected.inactive_android_stock_slot = None;
            expected.inactive_android_slot = None;
            expected.inactive_android_device_family.clear();
        }
        InstallTargetIdentity::InstalledRelease => {
            expected.inactive_android_present = true;
            expected.inactive_android_os_version = release.requires_base_os.clone();
            expected.inactive_android_quill_sha256 = release.requires_quill_sha256.clone();
            expected.inactive_android_runtime_channel = release.runtime_channel.clone();
            expected.inactive_android_release_id = release.id.clone();
            expected.inactive_android_stock_slot = Some(facts.running_slot);
            expected.inactive_android_slot = Some(facts.target_slot());
            expected.inactive_android_device_family = release.device.clone();
        }
    }
    Step::Rebind {
        expected: Box::new(expected),
        requirements: RebindRequirements {
            required_home_bytes: if prepared_stock {
                0
            } else {
                release.required_free_home_bytes(facts)
            },
            prepared_stock,
        },
    }
}

fn boot_rebind(facts: &DeviceFacts, prepared_stock: bool) -> Step {
    Step::Rebind {
        expected: Box::new(facts.clone()),
        requirements: RebindRequirements {
            // Booting an installed system creates no runtime or userdata file.
            required_home_bytes: 0,
            prepared_stock,
        },
    }
}

fn verify_installed_android_step(facts: &DeviceFacts, profile: &crate::BootProfile) -> Step {
    let release = &profile.release;
    let target = facts.target_slot();
    Step::VerifyInstalledAndroid {
        slot: target,
        partition: target.root_partition(&facts.mmc_device),
        base_os: release.requires_base_os.clone(),
        kernel_release: release.requires_kernel_release.clone(),
        quill_sha256: release.requires_quill_sha256.clone(),
        payload_manifest: profile.payload_manifest.clone(),
        payload_permissions: profile.payload_permissions.clone(),
        slotctl_sha256: release.slotctl.sha256.clone(),
        enabled_units: release.enabled_units.clone(),
        required_paths: release.required_paths.clone(),
        android_slot_masks: release.android_slot_masks.clone(),
        device_env: device_env(facts, release, target),
        runtime_channel: release.runtime_channel.clone(),
        runtime_rootfs_sha256: release.runtime_rootfs.sha256.clone(),
        runtime_overlay_sha256: release.runtime_overlay.sha256.clone(),
        data_bytes: release.data_bytes,
    }
}

fn stock_preparation_required(facts: &DeviceFacts) -> bool {
    facts.swu_status != 0
        || facts.swu_applied != 0
        || facts.auto_update_enabled
        || (facts.xovi_autostart_present && !facts.xovi_kill_switch)
        || !facts.updater_runtime_masked
}

/// Choices the user makes for one installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallOptions {
    /// Remove Android app data left by an earlier installation instead of
    /// keeping it. Irreversible, so it is never implied.
    #[serde(default)]
    pub replace_android_data: bool,
}

pub fn install_plan(facts: &DeviceFacts, release: &Release) -> Plan {
    install_plan_with(facts, release, InstallOptions::default())
}

pub fn install_plan_with(
    observed: &DeviceFacts,
    release: &Release,
    options: InstallOptions,
) -> Plan {
    let target = observed.target_slot();
    let partition = target.root_partition(&observed.mmc_device);
    let channel = format!("{RUNTIME_ROOT}/{}", release.runtime_channel);
    // Once the existing userdata file has been removed, the tablet no longer
    // reports one. Every later safety re-check, and the free space this plan
    // needs, must be measured against that state rather than the preflight.
    let mut without_userdata = observed.clone();
    without_userdata.reusable_android_data_channel.clear();
    without_userdata.reusable_android_data_bytes = 0;
    // Only the file in this release's channel is removed; one reported from
    // another channel stays where it is and keeps being reported.
    let facts = if options.replace_android_data
        && observed.reusable_android_data_channel == release.runtime_channel
    {
        &without_userdata
    } else {
        observed
    };
    let mut first = rebind(facts, release, false, InstallTargetIdentity::Preflight);
    if let Step::Rebind { expected, .. } = &mut first {
        **expected = observed.clone();
    }
    let mut steps = vec![first];
    // Settle leftover userdata first: a file that cannot be kept must stop the
    // installation before a download, a backup or a root write, not after.
    steps.push(Step::SettleExistingAndroidStorage {
        destination: format!("{channel}/android-data.ext4"),
        size_bytes: release.data_bytes,
        replace: options.replace_android_data,
    });

    for (name, artifact) in [
        ("host payload", &release.host_payload),
        ("boot writers", &release.boot_writers),
        ("container base", &release.runtime_rootfs),
        ("device overlay", &release.runtime_overlay),
        ("slot tool", &release.slotctl),
    ] {
        steps.push(Step::Download {
            artifact: name.to_string(),
            url: artifact.url.clone(),
            sha256: artifact.sha256.clone(),
            size_bytes: artifact.size_bytes,
            local_path: artifact.local_path.clone(),
        });
    }

    steps.push(rebind(
        facts,
        release,
        false,
        InstallTargetIdentity::Preflight,
    ));
    steps.push(Step::BackupSlot {
        slot: target,
        partition: partition.clone(),
        size_bytes: facts.root_bytes(target),
    });
    // A 4 GiB stream is long enough for device state to change. Bind again
    // immediately before preparation and the first inactive-root write.
    steps.push(rebind(
        facts,
        release,
        false,
        InstallTargetIdentity::Preflight,
    ));

    // The original inactive root now exists in the user-selected verified
    // backup folder. Quiesce the
    // stock updater before the first inactive-root write, then clone the
    // immutable running stock root directly to the target. An A/B update
    // normally leaves the inactive slot on an older version, and a reinstall
    // may find a previous Android host there; neither is a safe composition
    // base. The full read-back precedes the release-specific baseline audit.
    if stock_preparation_required(facts) {
        steps.push(Step::PrepareStock {
            mmc_device: facts.mmc_device.clone(),
            stock_slot: facts.running_slot,
        });
    }
    steps.push(rebind(
        facts,
        release,
        true,
        InstallTargetIdentity::Preflight,
    ));
    let source_partition = facts.running_slot.root_partition(&facts.mmc_device);
    let clone_size = facts.root_bytes(facts.running_slot);
    steps.push(Step::CloneStockRoot {
        source_slot: facts.running_slot,
        target_slot: target,
        source_partition: source_partition.clone(),
        target_partition: partition.clone(),
        size_bytes: clone_size,
    });
    steps.push(Step::VerifyClonedRoot {
        source_slot: facts.running_slot,
        target_slot: target,
        source_partition,
        target_partition: partition.clone(),
        size_bytes: clone_size,
    });
    steps.push(Step::VerifyInactiveRoot {
        slot: target,
        partition: partition.clone(),
        base_os: release.requires_base_os.clone(),
        kernel_release: release.requires_kernel_release.clone(),
        quill_sha256: release.requires_quill_sha256.clone(),
        writers_artifact: "boot writers".into(),
        writers_sha256: release.boot_writers.sha256.clone(),
    });
    // The stock root normally runs behind a read-only verified mapping. Its
    // raw journal can therefore be unusable even though every stock file is
    // valid. Normalize only the already-backed-up inactive clone, prove the
    // filesystem is clean without writing it, then repeat the reviewed stock
    // baseline audit before installing any payload.
    steps.push(rebind(
        facts,
        release,
        true,
        InstallTargetIdentity::StockClone,
    ));
    steps.push(Step::NormalizeInactiveFilesystem {
        slot: target,
        partition: partition.clone(),
    });
    steps.push(Step::VerifyInactiveFilesystem {
        slot: target,
        partition: partition.clone(),
    });
    steps.push(Step::VerifyInactiveRoot {
        slot: target,
        partition: partition.clone(),
        base_os: release.requires_base_os.clone(),
        kernel_release: release.requires_kernel_release.clone(),
        quill_sha256: release.requires_quill_sha256.clone(),
        writers_artifact: "boot writers".into(),
        writers_sha256: release.boot_writers.sha256.clone(),
    });
    steps.push(Step::InstallRuntimeAsset {
        artifact: "container base".into(),
        destination: format!("{channel}/redroid-rootfs.squashfs"),
        sha256: release.runtime_rootfs.sha256.clone(),
    });
    steps.push(Step::InstallRuntimeAsset {
        artifact: "device overlay".into(),
        destination: format!("{channel}/remarkable-android-overlay.squashfs"),
        sha256: release.runtime_overlay.sha256.clone(),
    });
    steps.push(Step::CreateAndroidStorage {
        destination: format!("{channel}/android-data.ext4"),
        size_bytes: release.data_bytes,
        label: ANDROID_DATA_LABEL.into(),
    });
    steps.push(Step::StageSlotTool {
        artifact: "slot tool".into(),
        destination: crate::remote::SLOTCTL_REMOTE_PATH.to_string(),
        sha256: release.slotctl.sha256.clone(),
    });

    steps.push(rebind(
        facts,
        release,
        true,
        InstallTargetIdentity::StockClone,
    ));
    steps.push(Step::ComposeAndroidRoot {
        slot: target,
        partition: partition.clone(),
        payload_artifact: "host payload".into(),
        payload_sha256: release.host_payload.sha256.clone(),
        writers_artifact: "boot writers".into(),
        writers_sha256: release.boot_writers.sha256.clone(),
        device_env: device_env(facts, release, target),
        enabled_units: release.enabled_units.clone(),
        android_slot_masks: release.android_slot_masks.clone(),
    });
    steps.push(Step::VerifyComposedRoot {
        slot: target,
        partition,
        payload_artifact: "host payload".into(),
        payload_sha256: release.host_payload.sha256.clone(),
        enabled_units: release.enabled_units.clone(),
        required_paths: release.required_paths.clone(),
        android_slot_masks: release.android_slot_masks.clone(),
    });
    steps.push(rebind(
        facts,
        release,
        true,
        InstallTargetIdentity::InstalledRelease,
    ));
    steps.push(Step::BootAndroid {
        device_family: release.device.clone(),
        mmc_device: facts.mmc_device.clone(),
        stock_slot: facts.running_slot,
        android_slot: target,
        slotctl_sha256: release.slotctl.sha256.clone(),
        timeout_s: 240,
    });
    steps.push(Step::ConfirmAndroidHealthy {
        android_slot: target,
        timeout_s: 300,
    });

    Plan {
        kind: PlanKind::Install,
        stock_update: None,
        // Deleting app data is a different decision from installing, so a
        // token shown for the keeping plan must not confirm the deleting one.
        confirmation: if options.replace_android_data {
            confirmation_token(PlanKind::Install, facts, target).replacen(
                "install:",
                "install-delete-app-data:",
                1,
            )
        } else {
            confirmation_token(PlanKind::Install, facts, target)
        },
        summary: format!(
            "Build {} on inactive slot {} from a fully verified clone of the running stock {} root, after preserving the original inactive root in the user-selected verified backup folder. Android becomes the persistent boot target and stock remains intact on slot {} as the automatic failure fallback. {}",
            release.name,
            target.as_str(),
            facts.os_version,
            facts.running_slot.as_str(),
            if options.replace_android_data {
                "Android app data left by an earlier installation is permanently deleted first."
            } else {
                "Android app data left by an earlier installation is checked, repaired if needed, and kept."
            }
        ),
        steps,
    }
}

/// Verify and boot a previously installed Android host without modifying or
/// reinstalling either root. The signed release supplies the exact payload
/// and runtime digests; only temporary staging, stock update guards, the slot
/// selector and reboot are changed.
pub fn boot_android_plan(facts: &DeviceFacts, profile: &crate::BootProfile) -> Plan {
    let release = &profile.release;
    let target = facts.target_slot();
    let prepare = stock_preparation_required(facts);
    let mut steps = vec![
        boot_rebind(facts, !prepare),
        verify_installed_android_step(facts, profile),
    ];
    if prepare {
        // Audit Android once before changing stock policy. Preparation only
        // changes the stock update guards; it never writes the Android root
        // or runtime. Re-read the tablet's identity, slot mapping and prepared
        // safety gates afterwards. The boot transaction checks the staged
        // slot-tool digest again immediately before changing the selector.
        steps.push(Step::PrepareStock {
            mmc_device: facts.mmc_device.clone(),
            stock_slot: facts.running_slot,
        });
        steps.push(boot_rebind(facts, true));
    }
    steps.push(Step::BootAndroid {
        device_family: release.device.clone(),
        mmc_device: facts.mmc_device.clone(),
        stock_slot: facts.running_slot,
        android_slot: target,
        slotctl_sha256: release.slotctl.sha256.clone(),
        timeout_s: 240,
    });
    steps.push(Step::ConfirmAndroidHealthy {
        android_slot: target,
        timeout_s: 300,
    });

    Plan {
        kind: PlanKind::BootAndroid,
        stock_update: None,
        confirmation: confirmation_token(PlanKind::BootAndroid, facts, target),
        summary: format!(
            "Verify the existing {} installation on inactive slot {} against its signed release, then make that slot the persistent boot target. No downloads or reinstallation. No root, Android data, or runtime file is rewritten.",
            release.name,
            target.as_str(),
        ),
        steps,
    }
}

pub fn update_stock_plan(facts: &DeviceFacts, index: &crate::ReleaseIndex) -> Result<Plan, String> {
    let crate::BaseMatch::UpdateStockFirst { needed_os, .. } = crate::classify_base(index, facts)
    else {
        return Err("No compatible stock upgrade can be prepared. Return to Checks; this installer cannot downgrade or reinstall stock.".into());
    };
    if facts.android_running
        || !facts.secure_boot_unlocked
        || !facts.root_read_only
        || facts.selected_slot != facts.running_slot
    {
        return Err("The tablet is not ready to prepare a stock update. Return to Checks and follow the listed steps.".into());
    }
    let stock = facts.running_slot;
    let steps = vec![
        Step::Rebind {
            expected: Box::new(facts.clone()),
            requirements: RebindRequirements {
                required_home_bytes: 0,
                prepared_stock: false,
            },
        },
        Step::UnmaskUpdater,
    ];
    let guide = StockUpdateGuide {
        required_os: needed_os.clone(),
        instructions: vec![
            "On the tablet, open Settings > General > Software and check for updates.".into(),
            format!("Install only if the offered version is exactly {needed_os}. If another version or no update is offered, stop and wait for a compatible Android release. This installer cannot select, reinstall or downgrade stock firmware."),
            "If the exact version is offered, keep the tablet plugged in while installing it. The stock updater replaces Android in the inactive slot if it is installed there.".into(),
            format!("After the update, restart and unlock the tablet. Reconnect with this installer to check that stock {needed_os}, its kernel and display driver match before installing Android again."),
        ],
    };
    Ok(Plan {
        kind: PlanKind::UpdateStock,
        confirmation: confirmation_token(PlanKind::UpdateStock, facts, stock),
        summary: format!(
            "Re-enable stock updates on {}. Afterwards, manually check whether the tablet offers exactly {needed_os}. No firmware is installed by this preparation.",
            facts.os_version
        ),
        steps,
        stock_update: Some(guide),
    })
}

/// Restore the tablet's inactive slot from a backup folder selected by the
/// user. This plan is intentionally independent of a release manifest:
/// recovery must remain available when the network or release service is not.
pub fn restore_plan(facts: &DeviceFacts, primary_set: PathBuf) -> Plan {
    let target = facts.target_slot();
    let partition = target.root_partition(&facts.mmc_device);
    let source = target;
    let backup_artifact = format!("stock root {}", source.as_str());
    let size_bytes = facts.root_bytes(source);
    let kind = PlanKind::Restore;
    let requirements = RebindRequirements {
        required_home_bytes: 0,
        prepared_stock: false,
    };
    let steps = vec![
        Step::Rebind {
            expected: Box::new(facts.clone()),
            requirements: requirements.clone(),
        },
        Step::VerifyRestoreBackup {
            slot: source,
            primary_set,
            expected: Box::new(facts.clone()),
            size_bytes,
        },
        Step::Rebind {
            expected: Box::new(facts.clone()),
            requirements,
        },
        Step::RestoreInactiveRoot {
            slot: target,
            source_slot: source,
            partition: partition.clone(),
            backup_artifact: backup_artifact.clone(),
            size_bytes,
        },
        Step::VerifyRestoredRoot {
            slot: target,
            source_slot: source,
            partition,
            backup_artifact,
            size_bytes,
        },
    ];
    Plan {
        kind,
        stock_update: None,
        confirmation: confirmation_token(kind, facts, target),
        summary: format!(
            "Restore inactive slot {} exactly as it was from its user-selected, device-bound, hash-verified backup. Running stock slot {} remains untouched and selected.",
            target.as_str(),
            facts.running_slot.as_str()
        ),
        steps,
    }
}

/// Remove Android without requiring a host backup: clone the immutable running
/// stock root directly onto the inactive Android slot, verify both full roots
/// match, then remove only project-owned runtime state.
pub fn uninstall_plan(facts: &DeviceFacts, action: RecoveryAction) -> Result<Plan, String> {
    if action == RecoveryAction::RestoreOnly {
        return Err("uninstall_plan requires an uninstall action".into());
    }
    let channel = uninstall_runtime_channel(facts)?;
    let target = facts.target_slot();
    let source = facts.running_slot;
    let source_partition = source.root_partition(&facts.mmc_device);
    let target_partition = target.root_partition(&facts.mmc_device);
    let size_bytes = facts.root_bytes(source);
    let requirements = RebindRequirements {
        required_home_bytes: 0,
        prepared_stock: false,
    };
    let steps = vec![
        Step::Rebind {
            expected: Box::new(facts.clone()),
            requirements: requirements.clone(),
        },
        Step::CloneStockRoot {
            source_slot: source,
            target_slot: target,
            source_partition: source_partition.clone(),
            target_partition: target_partition.clone(),
            size_bytes,
        },
        Step::VerifyClonedRoot {
            source_slot: source,
            target_slot: target,
            source_partition,
            target_partition,
            size_bytes,
        },
        Step::RemoveAndroidRuntime {
            runtime_root: format!("{RUNTIME_ROOT}/{channel}"),
            delete_user_data: action == RecoveryAction::UninstallDeleteData,
        },
        Step::RestoreStockPolicy,
    ];
    let action_text = if action == RecoveryAction::UninstallDeleteData {
        "permanently remove Android and its app data"
    } else {
        "remove Android while preserving app data"
    };
    Ok(Plan {
        kind: PlanKind::Uninstall,
        stock_update: None,
        confirmation: confirmation_token(PlanKind::Uninstall, facts, target),
        summary: format!(
            "Replace inactive slot {} with a fully verified clone of running stock slot {}, then {action_text}. No host backup is required for uninstall, and the running stock slot remains untouched and selected.",
            target.as_str(),
            source.as_str(),
        ),
        steps,
    })
}

/// Capture the cleanup target before cloning destroys the inactive marker.
/// Never guess between conflicting installed-runtime and retained-data records.
pub fn uninstall_runtime_channel(facts: &DeviceFacts) -> Result<&str, String> {
    let family = facts
        .device_family()
        .ok_or("Unsupported tablet for Android removal.")?;
    let installed = facts.inactive_android_runtime_channel.as_str();
    let retained = facts.reusable_android_data_channel.as_str();
    if !facts.inactive_android_device_family.is_empty()
        && facts.inactive_android_device_family != family
    {
        return Err("The installed Android device family does not match this tablet.".into());
    }
    if !installed.is_empty() && !retained.is_empty() && installed != retained {
        return Err("Android runtime and app-data folders disagree. Inspect recovery diagnostics before removing Android.".into());
    }
    let channel = if !installed.is_empty() {
        installed
    } else if !retained.is_empty() {
        retained
    } else if family == "chiappa" {
        "android13-chiappa"
    } else {
        DEFAULT_RUNTIME_CHANNEL
    };
    if channel.is_empty()
        || !channel
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || (family == "chiappa" && channel == DEFAULT_RUNTIME_CHANNEL)
        || (family == "ferrari" && channel == "android13-chiappa")
    {
        return Err(
            "The Android runtime folder is unsafe or belongs to a different tablet model.".into(),
        );
    }
    Ok(channel)
}
