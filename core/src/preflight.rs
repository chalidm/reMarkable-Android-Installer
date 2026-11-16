// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! The gate between "a tablet is plugged in" and "we are allowed to write to it".
//!
//! Every rule here guards against a concrete way an installation can damage a
//! tablet, and each one carries its own remedy so the UI can walk the user
//! through fixing it instead of just refusing.

use crate::facts::DeviceFacts;
use crate::manifest::{classify_base, BaseMatch, Release, ReleaseIndex};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    /// Installation may proceed, but the user should know.
    Warn,
    /// Installation is blocked until this is resolved.
    Blocked,
}

/// How a blocked check can be cleared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Remedy {
    /// The app can fix this itself, with the user's consent.
    Automatic { action: Action, label: String },
    /// Only the user can fix it, on the tablet or physically.
    Manual { instructions: String },
    /// Route the user into the dedicated stock-update flow.
    UpdateStock {
        device_os: String,
        needed_os: String,
    },
    /// Nothing can be done; this device or state is out of scope.
    Impossible { reason: String },
}

/// Repairs the app is allowed to perform. Deliberately a closed set: no rule
/// can invent an action, and nothing here writes a partition or a bootloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Run the audited stock-preparation transaction after final consent.
    PrepareStock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remedy: Option<Remedy>,
}

impl Check {
    fn pass(id: &'static str, title: &str, detail: String) -> Check {
        Check {
            id: id.to_string(),
            title: title.to_string(),
            status: Status::Pass,
            detail,
            remedy: None,
        }
    }

    fn blocked(id: &'static str, title: &str, detail: String, remedy: Remedy) -> Check {
        Check {
            id: id.to_string(),
            title: title.to_string(),
            status: Status::Blocked,
            detail,
            remedy: Some(remedy),
        }
    }

    fn warn(id: &'static str, title: &str, detail: String) -> Check {
        Check {
            id: id.to_string(),
            title: title.to_string(),
            status: Status::Warn,
            detail,
            remedy: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preflight {
    pub checks: Vec<Check>,
    /// The release this run would install, when the base matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
    pub base: BaseMatch,
}

impl Preflight {
    pub fn blocked(&self) -> Vec<&Check> {
        self.checks
            .iter()
            .filter(|check| check.status == Status::Blocked)
            .collect()
    }

    pub fn may_install(&self) -> bool {
        self.release_id.is_some()
            && self
                .blocked()
                .iter()
                .all(|check| matches!(check.remedy, Some(Remedy::Automatic { .. })))
    }

    /// Blocked checks the app could clear on its own, in the order to apply.
    pub fn automatic_actions(&self) -> Vec<Action> {
        let mut actions = Vec::new();
        for action in self
            .checks
            .iter()
            .filter(|check| check.status == Status::Blocked)
            .filter_map(|check| match &check.remedy {
                Some(Remedy::Automatic { action, .. }) => Some(*action),
                _ => None,
            })
        {
            if !actions.contains(&action) {
                actions.push(action);
            }
        }
        actions
    }
}

/// Minimum charge to start. A tablet that dies midway through writing the
/// inactive root leaves that slot corrupt; the running stock slot still boots,
/// but the user is left to work out why Android never appeared.
pub const MINIMUM_BATTERY_PERCENT: u32 = 50;
/// The verified Paper Pro-family A/B root band. The executor re-checks the same
/// bounds at every rebind; keeping one definition means the preflight a user
/// reads and the gate that actually blocks a write cannot drift apart.
pub const MINIMUM_ROOT_BYTES: u64 = 3_500_000_000;
pub const MAXIMUM_ROOT_BYTES: u64 = 4_500_000_000;

/// Safety gate for the separate "boot an existing installation" action.
/// This intentionally does not require the running stock release to match the
/// Android slot: stock may have been updated since Android was installed. The
/// inactive slot's read-only identity chooses the release, and execution then
/// proves all signed payload/runtime digests before changing boot state.
pub fn validate_android_boot(facts: &DeviceFacts, release: &Release) -> Result<(), String> {
    let family = facts
        .device_family()
        .ok_or_else(|| "this reMarkable model is not supported".to_string())?;
    if facts.android_running {
        return Err("Android is already running".into());
    }
    if !facts.secure_boot_unlocked {
        return Err("developer mode is not enabled".into());
    }
    if !facts.root_read_only
        || facts.root_source != facts.running_slot.root_partition(&facts.mmc_device)
        || facts.root_mounted(facts.target_slot())
    {
        return Err("booting Android requires a clean read-only stock boot with the inactive root unmounted".into());
    }
    if facts.selected_slot != facts.running_slot {
        return Err("the boot selector does not match the running stock slot".into());
    }
    if facts.root_a_bytes != facts.root_b_bytes
        || !(MINIMUM_ROOT_BYTES..=MAXIMUM_ROOT_BYTES).contains(&facts.root_a_bytes)
    {
        return Err("the A/B root layout is not the verified reMarkable layout".into());
    }
    let running_errors = match facts.running_slot {
        crate::facts::Slot::A => facts.root_a_errors,
        crate::facts::Slot::B => facts.root_b_errors,
    };
    if running_errors != 0 || facts.boot_flow != "regular" {
        return Err("the running stock boot is not acknowledged healthy and regular".into());
    }
    if facts.swu_applied != 0 || facts.swu_status > 1 {
        return Err("the stock updater is in a state the installer cannot safely cancel".into());
    }
    if facts.battery_percent < MINIMUM_BATTERY_PERCENT && !facts.battery_charging {
        return Err(format!(
            "battery must be at least {MINIMUM_BATTERY_PERCENT}% or charging"
        ));
    }
    if !facts.inactive_android_present
        || facts.inactive_android_stock_slot != Some(facts.running_slot)
        || facts.inactive_android_slot != Some(facts.target_slot())
    {
        return Err(
            "the inactive slot is not a complete Android host installed for this A/B mapping"
                .into(),
        );
    }
    if release.device != family
        || (!facts.inactive_android_device_family.is_empty()
            && facts.inactive_android_device_family != family)
        || release.requires_base_os != facts.inactive_android_os_version
        || release.requires_quill_sha256 != facts.inactive_android_quill_sha256
        || release.runtime_channel != facts.inactive_android_runtime_channel
        || release.id != facts.inactive_android_release_id
    {
        return Err(
            "the signed release does not match the Android installation on the inactive slot"
                .into(),
        );
    }
    Ok(())
}

pub fn evaluate(facts: &DeviceFacts, index: &ReleaseIndex) -> Preflight {
    let mut checks = Vec::new();

    checks.push(if let Some(marketing_name) = facts.marketing_name() {
        Check::pass(
            "device_model",
            &format!("{marketing_name} detected"),
            format!("{} ({})", facts.model, facts.compatible),
        )
    } else {
        Check::blocked(
            "device_model",
            "Unsupported device",
            format!(
                "Found '{}'. This installer supports the reMarkable Paper Pro and Paper Pro Move.",
                facts.model
            ),
            Remedy::Impossible {
                reason: "No Android payload targets this reMarkable hardware.".into(),
            },
        )
    });

    // A device already running the Android host has nothing to install onto:
    // its inactive slot is the user's stock escape hatch and must stay.
    if facts.android_running {
        checks.push(Check::blocked(
            "stock_running",
            "Android is already running",
            "The inactive slot holds your stock system, which must stay as the way back. Reboot into stock first.".into(),
            Remedy::Manual {
                instructions:
                    "Switch to the reMarkable session, then use the documented stock-recovery path before running this installer again."
                        .into(),
            },
        ));
    } else {
        checks.push(Check::pass(
            "stock_running",
            "Running the stock system",
            format!(
                "Stock {} on slot {}",
                facts.os_version,
                facts.running_slot.as_str()
            ),
        ));
    }

    checks.push(if facts.secure_boot_unlocked {
        Check::pass(
            "developer_mode",
            "Developer mode is on",
            "Secure boot reports unlocked.".into(),
        )
    } else {
        Check::blocked(
            "developer_mode",
            "Developer mode is off",
            "The tablet will not accept a third-party system while it is locked.".into(),
            Remedy::Manual {
                instructions:
                    "On the tablet: Settings > General > Software > Advanced > Developer mode. \
                     WARNING: turning developer mode on erases all user data on the tablet. \
                     Back up your notebooks first."
                        .into(),
            },
        )
    });

    // A pending OTA is armed to switch slots on the next boot. Writing Android
    // underneath that is how you get a half-updated, half-Android device.
    checks.push(if facts.swu_status == 0 && facts.swu_applied == 0 {
        Check::pass("no_pending_update", "No update is waiting", "No stock update is staged.".into())
    } else if facts.swu_status == 1 && facts.swu_applied == 0 {
        Check::blocked(
            "no_pending_update",
            "A stock update is waiting to install",
            format!(
                "swu_status={} swu_applied={}. The next reboot would switch slots and overwrite whatever we install.",
                facts.swu_status, facts.swu_applied
            ),
            Remedy::Automatic {
                action: Action::PrepareStock,
                label: "Cancel it inside the confirmed stock-preparation transaction".into(),
            },
        )
    } else {
        Check::blocked(
            "no_pending_update",
            "Unsupported stock update state",
            format!("swu_status={} swu_applied={}; the installer only knows how to handle idle or pending-reboot with swu_applied=0.", facts.swu_status, facts.swu_applied),
            Remedy::Impossible {
                reason: "Return the tablet to a clean, fully booted stock state before retrying.".into(),
            },
        )
    });

    checks.push(if facts.selected_slot == facts.running_slot {
        Check::pass(
            "selector_aligned",
            "Boot selector is consistent",
            format!("Next boot uses slot {}, the one running now.", facts.selected_slot.as_str()),
        )
    } else {
        Check::blocked(
            "selector_aligned",
            "Boot selector points elsewhere",
            format!(
                "Running slot {} but slot {} is selected for next boot; an earlier switch did not finish.",
                facts.running_slot.as_str(),
                facts.selected_slot.as_str()
            ),
            Remedy::Manual {
                instructions: "Stop here. Treat the selector as uncertain and use the documented stock/recovery inspection path before retrying.".into(),
            },
        )
    });

    checks.push(if facts.target_errors() == 0 {
        Check::pass(
            "target_error_counter",
            "Target slot has a clean boot record",
            format!("Slot {} failure counter is 0.", facts.target_slot().as_str()),
        )
    } else {
        Check::warn(
            "target_error_counter",
            "Target slot has recorded boot failures",
            format!("Slot {} failure counter is {}. The rollback-protected boot transaction arms a single first-boot attempt; Android clears the counter only after it proves healthy.", facts.target_slot().as_str(), facts.target_errors()),
        )
    });

    let running_errors = match facts.running_slot {
        crate::facts::Slot::A => facts.root_a_errors,
        crate::facts::Slot::B => facts.root_b_errors,
    };
    checks.push(if running_errors == 0 {
        Check::pass(
            "stock_error_counter",
            "Running stock slot is healthy",
            format!("Slot {} failure counter is 0.", facts.running_slot.as_str()),
        )
    } else {
        Check::blocked(
            "stock_error_counter",
            "Running stock slot is not acknowledged healthy",
            format!(
                "Slot {} failure counter is {}.",
                facts.running_slot.as_str(),
                running_errors
            ),
            Remedy::Manual {
                instructions:
                    "Restart stock normally and let it complete boot before re-running the checks."
                        .into(),
            },
        )
    });

    checks.push(
        if facts.battery_percent >= MINIMUM_BATTERY_PERCENT || facts.battery_charging {
            Check::pass(
                "battery",
                "Battery is sufficient",
                format!(
                    "{}%{}",
                    facts.battery_percent,
                    if facts.battery_charging {
                        ", charging"
                    } else {
                        ""
                    }
                ),
            )
        } else {
            Check::blocked(
                "battery",
                "Battery too low to flash safely",
                format!(
                    "{}% and not charging; {MINIMUM_BATTERY_PERCENT}% or a charger is required.",
                    facts.battery_percent
                ),
                Remedy::Manual {
                    instructions:
                        "Leave the tablet plugged in for a few minutes, then re-run the checks."
                            .into(),
                },
            )
        },
    );

    checks.push(if facts.boot_flow == "regular" {
        Check::pass(
            "boot_flow",
            "Normal boot mode",
            "Boot flow is regular.".into(),
        )
    } else {
        Check::blocked(
            "boot_flow",
            "Unusual boot mode",
            format!(
                "Boot flow reports '{}' rather than 'regular'.",
                facts.boot_flow
            ),
            Remedy::Manual {
                instructions: "Boot stock normally and re-run the checks. Do not install from a recovery or special boot flow.".into(),
            },
        )
    });

    checks.push(if facts.root_read_only {
        Check::pass(
            "root_read_only",
            "Stock root is read-only",
            facts.root_source.clone(),
        )
    } else {
        Check::blocked(
            "root_read_only",
            "Stock root is writable",
            format!(
                "{} is not mounted read-only, so its block backup may be inconsistent.",
                facts.root_source
            ),
            Remedy::Manual {
                instructions: "Restart into an untouched stock boot and re-run the checks.".into(),
            },
        )
    });

    let expected_root = facts.running_slot.root_partition(&facts.mmc_device);
    checks.push(if facts.root_source == expected_root && !facts.root_mounted(facts.target_slot()) {
        Check::pass("root_identity", "Root slots are safely identified", format!("Running {}; inactive {} is unmounted.", facts.root_source, facts.target_slot().root_partition(&facts.mmc_device)))
    } else {
        Check::blocked(
            "root_identity",
            "Root device or mount state is unsafe",
            format!("running source={}, expected={}, inactive mounted={}", facts.root_source, expected_root, facts.root_mounted(facts.target_slot())),
            Remedy::Impossible { reason: "The installer will never write while the live root identity is ambiguous or the inactive root is mounted.".into() },
        )
    });

    checks.push(
        if facts.root_bytes(facts.running_slot) == facts.root_bytes(facts.target_slot())
            && (3_500_000_000..=4_500_000_000).contains(&facts.root_bytes(facts.target_slot()))
        {
            Check::pass(
                "root_layout",
                "Stock A/B root layout verified",
                format!("{} bytes per root.", facts.root_bytes(facts.target_slot())),
            )
        } else {
            Check::blocked(
                "root_layout",
                "Unexpected root partition layout",
                format!(
                    "root A={} bytes, root B={} bytes",
                    facts.root_a_bytes, facts.root_b_bytes
                ),
                Remedy::Impossible {
                    reason: "This installer supports only the verified equal A/B root partitions."
                        .into(),
                },
            )
        },
    );

    checks.push(
        if facts.serial_hash.len() == 64
            && facts
                .serial_hash
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            Check::pass(
                "device_identity",
                "Physical device identity captured",
                format!("eMMC CID hash {}…", &facts.serial_hash[..10]),
            )
        } else {
            Check::blocked(
                "device_identity",
                "Physical device identity is invalid",
                "The eMMC CID could not be bound to this plan.".into(),
                Remedy::Impossible {
                    reason: "Repeat from a clean stock boot; do not bypass device binding.".into(),
                },
            )
        },
    );

    const REQUIRED_COMMANDS: &[&str] = &[
        "awk",
        "busctl",
        "cat",
        "chmod",
        "chown",
        "cp",
        "cut",
        "dd",
        "dirname",
        "e2fsck",
        "find",
        "grep",
        "ip",
        "ln",
        "mkdir",
        "mkfs.ext4",
        "modprobe",
        "mount",
        "mv",
        "readlink",
        "rm",
        "rmdir",
        "sed",
        "sha256sum",
        "sleep",
        "stat",
        "sync",
        "sysctl",
        "systemctl",
        "systemd-inhibit",
        "tail",
        "tar",
        "tr",
        "umount",
        "wpa_cli",
    ];
    let missing: Vec<_> = REQUIRED_COMMANDS
        .iter()
        .filter(|name| !facts.runtime_commands.iter().any(|seen| seen == **name))
        .copied()
        .collect();
    checks.push(if missing.is_empty() {
        Check::pass(
            "runtime_commands",
            "Required stock tools are available",
            "All audited preparation and runtime commands were found.".into(),
        )
    } else {
        Check::blocked(
            "runtime_commands",
            "Stock tools are missing",
            format!("Missing: {}", missing.join(", ")),
            Remedy::Impossible {
                reason: "The running stock root is not a reviewed installer baseline.".into(),
            },
        )
    });

    let base = classify_base(index, facts);
    let release: Option<&Release> = index.installable(facts);

    match &base {
        BaseMatch::Ready { release_id } => {
            checks.push(Check::pass(
                "base_version",
                "A matching Android image is published",
                format!(
                    "Release {release_id} is built for stock {}.",
                    facts.os_version
                ),
            ));
        }
        BaseMatch::UpdateStockFirst {
            device_os,
            needed_os,
            ..
        } => {
            checks.push(Check::blocked(
                "base_version",
                "Your stock version has no matching image",
                format!(
                    "This tablet runs stock {device_os}; the published Android image is built on stock {needed_os}. \
                     Android inherits the stock display driver, so the versions must match. \
                     The tablet must offer exactly {needed_os}; this installer only re-enables updates."
                ),
                Remedy::UpdateStock {
                    device_os: device_os.clone(),
                    needed_os: needed_os.clone(),
                },
            ));
        }
        BaseMatch::UnsupportedStock {
            device_os,
            available_os,
        } => {
            checks.push(Check::blocked(
                "base_version",
                "No compatible stock upgrade is available in this catalog",
                format!(
                    "This tablet runs stock {device_os}. Published Android images require stock {}.",
                    available_os.join(", ")
                ),
                Remedy::Impossible {
                    reason: "The stock updater cannot install an older version. No update is suggested if the current version is unrecognized. This installer cannot downgrade or reinstall stock. Wait for an Android release matching your current stock OS.".into(),
                },
            ));
        }
        BaseMatch::IncompatibleAbi {
            device_os,
            release_id,
        } => {
            checks.push(Check::blocked(
                "base_version",
                "Stock display ABI does not match the release",
                format!("Release {release_id} names stock {device_os}, but the exact kernel or Quill library differs."),
                Remedy::Impossible { reason: "Use a release that pins this exact OS/kernel/Quill combination; do not install by version number alone.".into() },
            ));
        }
        BaseMatch::NoRelease { device_os } => {
            checks.push(Check::blocked(
                "base_version",
                "No Android image is published for this device",
                format!("Nothing in the release index applies to stock {device_os}."),
                Remedy::Impossible {
                    reason: "Wait for a release that names this device and stock version.".into(),
                },
            ));
        }
    }

    if let Some(release) = release {
        let needed = release.required_free_home_bytes(facts);
        let reuses_data = facts.reusable_android_data_channel == release.runtime_channel
            && facts.reusable_android_data_bytes == release.data_bytes;
        checks.push(if facts.home_free_bytes >= needed {
            Check::pass(
                "home_space",
                "Enough free storage",
                if reuses_data {
                    format!(
                        "{} GB free; Android app data from an earlier installation will be checked, repaired if needed, and kept.",
                        facts.home_free_bytes / 1_000_000_000
                    )
                } else {
                    format!("{} GB free.", facts.home_free_bytes / 1_000_000_000)
                },
            )
        } else {
            Check::blocked(
                "home_space",
                "Not enough free storage",
                format!(
                    "{} GB free, {} GB needed for the Android runtime files.",
                    facts.home_free_bytes / 1_000_000_000,
                    needed / 1_000_000_000
                ),
                Remedy::Manual {
                    instructions: "Remove some documents from the tablet, or sync and delete large PDFs, then re-run the checks.".into(),
                },
            )
        });

        // Android is composed onto a verified copy of the running stock root,
        // written only to the target. The roots therefore must be an
        // interchangeable pair; the current contents of the inactive one may
        // legitimately be an older stock version or a previous Android host.
        let target_bytes = facts.root_bytes(facts.target_slot());
        checks.push(
            if target_bytes == facts.root_bytes(facts.running_slot)
                && (MINIMUM_ROOT_BYTES..=MAXIMUM_ROOT_BYTES).contains(&target_bytes)
            {
                Check::pass(
                    "slot_layout",
                    "Target slot matches the running one",
                    format!(
                        "Slot {} holds {} bytes, the same as the running slot.",
                        facts.target_slot().as_str(),
                        target_bytes
                    ),
                )
            } else {
                Check::blocked(
                    "slot_layout",
                    "The two system slots are not an interchangeable pair",
                    format!(
                        "Slot {} is {} bytes; the running slot {} is {}.",
                        facts.target_slot().as_str(),
                        target_bytes,
                        facts.running_slot.as_str(),
                        facts.root_bytes(facts.running_slot)
                    ),
                    Remedy::Impossible {
                        reason:
                            "The partition layout does not match what this release was built for."
                                .into(),
                    },
                )
            },
        );
    }

    let update_safe = !facts.auto_update_enabled
        && (!facts.xovi_autostart_present || facts.xovi_kill_switch)
        && facts.updater_runtime_masked;
    checks.push(if update_safe {
        Check::pass("stock_prepared", "Stock update guards are already active", "Automatic updates are off, Xovi is inhibited when present, and update services are runtime-masked.".into())
    } else {
        Check::blocked(
            "stock_prepared",
            "Stock update guards need preparation",
            "Before any system write, the confirmed plan will disable automatic updates, inhibit Xovi autostart, and runtime-mask the stock updater.".into(),
            Remedy::Automatic { action: Action::PrepareStock, label: "Run the audited stock-preparation transaction after final confirmation".into() },
        )
    });

    Preflight {
        checks,
        release_id: release.map(|release| release.id.clone()),
        base,
    }
}
