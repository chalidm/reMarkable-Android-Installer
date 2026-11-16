// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Device rules for the reMarkable Paper Pro and Paper Pro Move Android installer.
//!
//! This crate holds every decision that can affect a tablet, and performs no
//! I/O of its own: it parses a read-only inventory, decides what is safe, and
//! emits an ordered plan. The Tauri layer may only execute steps this crate
//! produced. Splitting it this way means the dangerous logic is testable on any
//! machine, without a device attached.
//!
//! Safety properties this crate is responsible for:
//!
//! * The running root is never a write target. `DeviceFacts::target_slot` is
//!   always the other slot, so the system the user is currently booted into -
//!   their way back - cannot be touched.
//! * The eMMC boot areas are never written. They are per slot
//!   (`mmcblk0boot0`/`boot1`) and a vendor OTA rewrites the one belonging to
//!   the slot it updates; matching that behaviour is not needed to boot Android
//!   and is the one mistake that could leave a device unable to start. No step
//!   in [`plan`] can express it.
//! * An image is only installed onto the exact stock release it was built from.
//!   The Android host inherits the stock userspace and the vendor e-paper
//!   library, whose ABI changes between releases.
//! * A staged stock OTA is cancelled before anything is written, because it is
//!   armed to switch slots on the next boot.
//! * The write is always followed by a read-back hash comparison.
//! * The original inactive stock root is saved automatically with a bound
//!   inventory and exact basename checksum sidecar in the user-selected backup
//!   folder before it is changed.

pub mod boot_profiles;
pub use boot_profiles::{embedded_boot_profiles, BootProfile, BootProfiles};
pub mod build_config;
pub mod facts;
pub mod manifest;
pub mod plan;
pub mod preflight;
pub mod remote;

pub use facts::{DeviceFacts, Slot, INVENTORY_SCRIPT};
pub use manifest::{
    classify_base, default_device_env, default_enabled_units, default_required_paths,
    validate_trusted_release_keys, verify_signed_release_index, Artifact, BaseMatch,
    CatalogTrustPolicy, DistributionMode, ManifestError, Release, ReleaseIndex, ReleaseSignature,
    SignedReleaseIndex, TrustedReleaseKey, TrustedReleaseKeys, VerifiedReleaseIndex,
    DEFAULT_RUNTIME_CHANNEL,
};
pub use plan::{
    boot_android_plan, install_plan, install_plan_with, restore_plan, uninstall_plan,
    update_stock_plan, InstallOptions, Plan, PlanKind, RebindRequirements, RecoveryAction, Step,
    INITIAL_RISK_NOTICE, WRITE_RISK_ACKNOWLEDGEMENT, WRITE_RISK_NOTICE,
};
pub use preflight::{evaluate, validate_android_boot, Action, Check, Preflight, Remedy, Status};
pub use remote::{remote_op, RemoteOp, SLOTCTL_REMOTE_PATH};

#[cfg(test)]
mod tests;
pub use build_config::{installer_build_config, InstallerBuildConfig, ProjectLinks};
