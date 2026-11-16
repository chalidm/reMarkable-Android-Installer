// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
use crate::facts::{DeviceFacts, Slot};
use crate::manifest::{
    default_device_env, Artifact, BaseMatch, CatalogTrustPolicy, DistributionMode, Release,
    ReleaseIndex, SUPPORTED_SCHEMA,
};
use crate::plan::{
    boot_android_plan, install_plan, update_stock_plan, PlanKind, RebindRequirements, Step,
};
use crate::preflight::{evaluate, validate_android_boot, Action, Remedy, Status};

const GIB4: u64 = 4 * 1024 * 1024 * 1024;

fn sample_inventory() -> String {
    [
        "model=reMarkable Ferrari,",
        "compatible=fsl,imx8mm,",
        "os_version=3.28.0.164",
        "kernel_release=6.12.49+git-imx8mm-ferrari-gf4c2ab7040e8",
        "quill_library_sha256=3f76b7db328f7e16cde2d360ebe4a1db043a113cd2386d4c995cc4d25a0eeaec",
        "root_source=/dev/mmcblk0p3",
        "root_read_only=yes",
        "mmc_device=/dev/mmcblk0",
        "serial_hash=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "running_slot=b",
        "selected_slot=b",
        "root_a_errors=0",
        "root_b_errors=0",
        "swu_status=0",
        "swu_applied=0",
        "boot_flow=regular",
        "secure_boot=unlocked",
        "battery_percent=88",
        "battery_status=Discharging",
        "home_free_bytes=27000000000",
        "reusable_android_data_channel=",
        "reusable_android_data_bytes=0",
        "root_a_bytes=4294967296",
        "root_b_bytes=4294967296",
        "root_a_mounted=no",
        "root_b_mounted=yes",
        "updater_runtime_masked=yes",
        "android_present=no",
        "inactive_android_present=no",
        "inactive_android_os_version=",
        "inactive_android_quill_sha256=",
        "inactive_android_runtime_channel=",
        "inactive_android_release_id=",
        "inactive_android_stock_slot=",
        "inactive_android_slot=",
        "auto_update_enabled=no",
        "xovi_autostart_present=no",
        "xovi_kill_switch=no",
        "runtime_commands=awk,busctl,cat,chmod,chown,cp,cut,dd,dirname,e2fsck,find,grep,ip,ln,mkdir,mkfs.ext4,modprobe,mount,mv,readlink,rm,rmdir,sed,sha256sum,sleep,stat,sync,sysctl,systemctl,systemd-inhibit,tail,tar,tr,umount,wpa_cli",
        "lpgpr_dir=/sys/devices/platform/lpgpr",
    ]
    .join("\n")
}

fn facts() -> DeviceFacts {
    DeviceFacts::parse(&sample_inventory()).expect("sample inventory parses")
}

fn move_facts() -> DeviceFacts {
    DeviceFacts::parse(
        &sample_inventory()
            .replace("model=reMarkable Ferrari,", "model=reMarkable Chiappa,")
            .replace("compatible=fsl,imx8mm,", "compatible=fsl,imx93,")
            .replace("os_version=3.28.0.164", "os_version=3.27.3.0")
            .replace(
                "kernel_release=6.12.49+git-imx8mm-ferrari-gf4c2ab7040e8",
                "kernel_release=6.12.49+git-imx93-chiappa-g68b95e858a0a",
            )
            .replace(
                "quill_library_sha256=3f76b7db328f7e16cde2d360ebe4a1db043a113cd2386d4c995cc4d25a0eeaec",
                "quill_library_sha256=0fadcef12749dd2bfd6b95c18abd36374243baef2a1321d7c81797af12af0261",
            ),
    )
    .expect("Paper Pro Move inventory parses")
}

fn facts_with_installed_android() -> DeviceFacts {
    DeviceFacts::parse(
        &sample_inventory()
            .replace("inactive_android_present=no", "inactive_android_present=yes")
            .replace(
                "inactive_android_os_version=",
                "inactive_android_os_version=3.28.0.164",
            )
            .replace(
                "inactive_android_quill_sha256=",
                "inactive_android_quill_sha256=3f76b7db328f7e16cde2d360ebe4a1db043a113cd2386d4c995cc4d25a0eeaec",
            )
            .replace(
                "inactive_android_runtime_channel=",
                "inactive_android_runtime_channel=android13",
            )
            .replace(
                "inactive_android_release_id=",
                "inactive_android_release_id=android13-3.28.0.164",
            )
            .replace("inactive_android_stock_slot=", "inactive_android_stock_slot=b")
            .replace("inactive_android_slot=", "inactive_android_slot=a"),
    )
    .expect("installed Android inventory parses")
}

fn artifact(sha: &str, size: u64) -> Artifact {
    Artifact {
        url: format!("https://example.invalid/{sha}.bin"),
        sha256: sha.to_string(),
        size_bytes: size,
        local_path: None,
    }
}

/// The shape [`ReleaseIndex::from_local`] receives: a real file on this
/// computer, with the url reduced to a label for the UI.
fn local_artifact(sha: &str, size: u64, name: &str) -> Artifact {
    Artifact {
        url: name.to_string(),
        sha256: sha.to_string(),
        size_bytes: size,
        local_path: Some(std::path::PathBuf::from(format!("/tmp/{name}"))),
    }
}

fn release_for(base: &str) -> Release {
    Release {
        name: format!("Android 13 on {base}"),
        id: format!("android13-{base}"),
        requires_base_os: base.to_string(),
        requires_kernel_release: "6.12.49+git-imx8mm-ferrari-gf4c2ab7040e8".into(),
        requires_quill_sha256: "3f76b7db328f7e16cde2d360ebe4a1db043a113cd2386d4c995cc4d25a0eeaec"
            .into(),
        device: "ferrari".into(),
        host_payload: artifact(&"a".repeat(64), 62_000_000),
        boot_writers: artifact(&"f".repeat(64), 4_096),
        runtime_rootfs: artifact(&"b".repeat(64), 500_000_000),
        runtime_overlay: artifact(&"c".repeat(64), 44_000_000),
        data_bytes: 8 * 1024 * 1024 * 1024,
        runtime_channel: "android13".into(),
        enabled_units: vec![
            "rm-android-displayd.service".into(),
            "rm-androidd.service".into(),
            "rm-android-container.service".into(),
        ],
        required_paths: vec!["boot/fitImage".into(), "usr/bin/runc".into()],
        android_slot_masks: vec![],
        slotctl: artifact(&"e".repeat(64), 1_300_000),
        corresponding_source: Some(artifact(&"d".repeat(64), 350_000_000)),
        device_env: default_device_env(),
        notes: String::new(),
    }
}

fn release_for_move() -> Release {
    let mut release = release_for("3.27.3.0");
    release.name = "Android 13 for Paper Pro Move".into();
    release.id = "android13-chiappa-3.27.3.0".into();
    release.device = "chiappa".into();
    release.requires_kernel_release = "6.12.49+git-imx93-chiappa-g68b95e858a0a".into();
    release.requires_quill_sha256 =
        "0fadcef12749dd2bfd6b95c18abd36374243baef2a1321d7c81797af12af0261".into();
    release.runtime_channel = "android13-chiappa".into();
    release.required_paths[0] = "boot/fitImage.ahab".into();
    for (key, value) in [
        ("RM_DEVICE_FAMILY", "chiappa"),
        ("RM_ANDROID_RUNTIME_CHANNEL", "android13-chiappa"),
        ("RM_ANDROID_GPU_MODE", "software"),
        ("RM_ANDROID_WIDTH", "954"),
        ("RM_ANDROID_HEIGHT", "1696"),
        ("RM_ANDROID_DPI", "264"),
    ] {
        release.device_env.insert(key.into(), value.into());
    }
    release
}

fn index_for(bases: &[&str]) -> ReleaseIndex {
    ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: bases.iter().map(|base| release_for(base)).collect(),
    }
}

fn place_installation_artifacts(release: &mut Release, directory: &str) {
    for (artifact, name) in [
        (&mut release.host_payload, "host.tar"),
        (&mut release.boot_writers, "boot-writers.sha256"),
        (&mut release.runtime_rootfs, "rootfs.squashfs"),
        (&mut release.runtime_overlay, "overlay.squashfs"),
        (&mut release.slotctl, "rm-slotctl"),
    ] {
        artifact.url = format!("https://downloads.example/releases/{directory}/{name}");
    }
}

#[test]
fn inventory_parses_every_field() {
    let facts = facts();
    assert!(facts.is_paper_pro());
    assert_eq!(facts.os_version, "3.28.0.164");
    assert_eq!(facts.running_slot, Slot::B);
    assert!(facts.secure_boot_unlocked);
    assert!(facts.updater_runtime_masked);
    assert!(!facts.android_running);
    assert!(!facts.battery_charging);
}

#[test]
fn paper_pro_move_selects_only_the_chiappa_cpu_payload() {
    let facts = move_facts();
    assert!(facts.is_paper_pro_move());
    assert_eq!(facts.device_family(), Some("chiappa"));
    assert_eq!(facts.marketing_name(), Some("reMarkable Paper Pro Move"));

    let move_release = release_for_move();
    let ferrari_release = release_for("3.27.3.0");
    let index = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![ferrari_release, move_release.clone()],
    };
    let selected = index.installable(&facts).expect("Move release matches");
    assert_eq!(selected.id, move_release.id);
    assert_eq!(selected.device_env["RM_ANDROID_GPU_MODE"], "software");
    assert_eq!(selected.required_paths[0], "boot/fitImage.ahab");
    assert!(evaluate(&facts, &index).may_install());

    let plan = install_plan(&facts, selected);
    assert!(plan.steps.iter().any(|step| matches!(
        step,
        Step::BootAndroid { device_family, .. } if device_family == "chiappa"
    )));
}

#[test]
fn inactive_root_inventory_is_read_only_and_always_cleans_up() {
    assert!(crate::facts::INVENTORY_SCRIPT.contains("mount -o ro,noload"));
    assert!(crate::facts::INVENTORY_SCRIPT.contains("trap cleanup_probe EXIT HUP INT TERM"));
    assert!(crate::facts::INVENTORY_SCRIPT.contains("umount \"$probe\""));
    assert!(crate::facts::INVENTORY_SCRIPT.contains("trap - EXIT HUP INT TERM"));
    assert!(!crate::facts::INVENTORY_SCRIPT.contains("source \"$inactive_env\""));
}

#[test]
fn missing_inventory_field_is_an_error_not_a_default() {
    // Silently defaulting a boot-state field would be the worst possible bug
    // here: it would let a rule pass on a device we failed to read.
    let truncated = sample_inventory().replace("swu_status=0\n", "");
    let error = DeviceFacts::parse(&truncated).unwrap_err();
    assert!(error.0.contains("swu_status"), "{error}");
}

#[test]
fn malformed_or_spoofed_inventory_cannot_relax_a_safety_fact() {
    for spoiled in [
        sample_inventory().replace("root_a_mounted=no", "root_a_mounted=unknown"),
        sample_inventory().replace("mmc_device=/dev/mmcblk0", "mmc_device=/dev/other"),
        format!("{}\nroot_a_mounted=no", sample_inventory()),
        format!("{}\nunexpected=value", sample_inventory()),
    ] {
        assert!(DeviceFacts::parse(&spoiled).is_err());
    }
}

#[test]
fn the_running_slot_is_never_the_write_target() {
    for running in ["a", "b"] {
        let facts = DeviceFacts::parse(
            &sample_inventory()
                .replace("running_slot=b", &format!("running_slot={running}"))
                .replace("selected_slot=b", &format!("selected_slot={running}")),
        )
        .unwrap();
        assert_ne!(facts.target_slot(), facts.running_slot);
        let plan = install_plan(&facts, &release_for("3.28.0.164"));
        for step in &plan.steps {
            if let Step::ComposeAndroidRoot {
                slot, partition, ..
            }
            | Step::NormalizeInactiveFilesystem { slot, partition } = step
            {
                assert_ne!(*slot, facts.running_slot);
                assert_ne!(
                    *partition,
                    facts.running_slot.root_partition("/dev/mmcblk0")
                );
            }
        }
    }
}

#[test]
fn no_plan_can_write_a_boot_area() {
    // The eMMC boot areas hold the per-slot bootloader. Nothing we do needs to
    // touch them, and touching them is the one way to make a tablet unbootable.
    let facts = facts();
    let plans = [
        install_plan(&facts, &release_for("3.28.0.164")),
        update_stock_plan(&facts, &index_for(&["3.29.0.0"])).unwrap(),
    ];
    for plan in plans {
        let serialized = serde_json::to_string(&plan).unwrap();
        for forbidden in [
            "boot0",
            "boot1",
            "mmcblk0boot",
            "imx-boot",
            "partconf",
            "bootpart",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "plan mentions {forbidden}: {serialized}"
            );
        }
    }
}

#[test]
fn a_healthy_device_may_install() {
    let preflight = evaluate(&facts(), &index_for(&["3.28.0.164"]));
    assert!(preflight.may_install(), "{:?}", preflight.blocked());
    assert_eq!(
        preflight.release_id.as_deref(),
        Some("android13-3.28.0.164")
    );
}

#[test]
fn stable_catalog_selects_the_exact_stock_release_and_versioned_folder() {
    let mut newest = release_for("3.28.0.164");
    newest.host_payload.url = "https://downloads.example/releases/3.28.0.164/host.tar".into();
    let mut older = release_for("3.27.3.0");
    older.host_payload.url = "https://downloads.example/releases/3.27.3.0/host.tar".into();
    let catalog = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![newest, older],
    };

    let selected = catalog.installable(&facts()).expect("3.28 release matches");
    assert_eq!(selected.id, "android13-3.28.0.164");
    assert!(selected.host_payload.url.contains("/3.28.0.164/"));

    let older_facts = DeviceFacts::parse(&sample_inventory().replace("3.28.0.164", "3.27.3.0"))
        .expect("older stock inventory parses");
    let selected = catalog
        .installable(&older_facts)
        .expect("3.27 release matches");
    assert_eq!(selected.id, "android13-3.27.3.0");
    assert!(selected.host_payload.url.contains("/3.27.3.0/"));
}

#[test]
fn stable_catalog_prefers_the_newest_entry_for_the_same_stock_abi() {
    let mut newest = release_for("3.27.3.0");
    newest.id = "android13-3.27.3.0-2026-09".into();
    newest.host_payload.url = "https://downloads.example/releases/3.27.3.0/2026-09/host.tar".into();
    let mut previous = release_for("3.27.3.0");
    previous.id = "android13-3.27.3.0-2026-08".into();
    previous.host_payload.url =
        "https://downloads.example/releases/3.27.3.0/2026-08/host.tar".into();
    let catalog = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![newest, previous],
    };
    let device = DeviceFacts::parse(&sample_inventory().replace("3.28.0.164", "3.27.3.0"))
        .expect("3.27 stock inventory parses");

    let selected = catalog.installable(&device).expect("release matches");
    assert_eq!(selected.id, "android13-3.27.3.0-2026-09");
    assert!(selected.host_payload.url.contains("/2026-09/"));
}

#[test]
fn every_external_stock_tool_is_a_preflight_gate() {
    for command in ["dirname", "sleep"] {
        let mut missing = facts();
        missing.runtime_commands.retain(|seen| seen != command);
        let preflight = evaluate(&missing, &index_for(&["3.28.0.164"]));
        assert!(preflight.checks.iter().any(|check| {
            check.id == "runtime_commands"
                && check.status == Status::Blocked
                && check.detail.contains(command)
        }));
    }
}

#[test]
fn a_mismatched_base_routes_to_the_update_path() {
    let older = DeviceFacts::parse(&sample_inventory().replace("3.28.0.164", "3.27.1.0")).unwrap();
    let preflight = evaluate(&older, &index_for(&["3.28.0.164"]));
    assert!(!preflight.may_install());
    let check = preflight
        .checks
        .iter()
        .find(|check| check.id == "base_version")
        .unwrap();
    assert_eq!(check.status, Status::Blocked);
    match check.remedy.as_ref().unwrap() {
        Remedy::UpdateStock {
            device_os,
            needed_os,
        } => {
            assert_eq!(device_os, "3.27.1.0");
            assert_eq!(needed_os, "3.28.0.164");
        }
        other => panic!("expected the update route, got {other:?}"),
    }
}

#[test]
fn matching_img_version_with_a_different_kernel_is_blocked() {
    let changed = DeviceFacts::parse(&sample_inventory().replace(
        "kernel_release=6.12.49+git-imx8mm-ferrari-gf4c2ab7040e8",
        "kernel_release=6.12.49+unexpected",
    ))
    .unwrap();
    let preflight = evaluate(&changed, &index_for(&["3.28.0.164"]));
    assert!(!preflight.may_install());
    assert!(matches!(preflight.base, BaseMatch::IncompatibleAbi { .. }));
}

#[test]
fn a_pending_update_blocks_and_is_repairable() {
    let staged =
        DeviceFacts::parse(&sample_inventory().replace("swu_status=0", "swu_status=1")).unwrap();
    let preflight = evaluate(&staged, &index_for(&["3.28.0.164"]));
    assert!(
        preflight.may_install(),
        "automatic preparation is part of the confirmed plan"
    );
    assert!(preflight
        .automatic_actions()
        .contains(&Action::PrepareStock));
    // And the install plan must clear it before writing anything.
    let plan = install_plan(&staged, &release_for("3.28.0.164"));
    let prepare = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::PrepareStock { .. }))
        .expect("plan cancels the pending update");
    let write = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::ComposeAndroidRoot { .. }))
        .unwrap();
    assert!(
        prepare < write,
        "the pending update must be cancelled first"
    );
}

#[test]
fn a_locked_device_is_blocked_with_a_data_loss_warning() {
    let locked = DeviceFacts::parse(
        &sample_inventory().replace("secure_boot=unlocked", "secure_boot=locked"),
    )
    .unwrap();
    let preflight = evaluate(&locked, &index_for(&["3.28.0.164"]));
    let check = preflight
        .checks
        .iter()
        .find(|check| check.id == "developer_mode")
        .unwrap();
    assert_eq!(check.status, Status::Blocked);
    match check.remedy.as_ref().unwrap() {
        Remedy::Manual { instructions } => {
            assert!(instructions.contains("erases"), "must warn about data loss");
        }
        other => panic!("expected manual remedy, got {other:?}"),
    }
}

#[test]
fn a_flat_battery_blocks_unless_charging() {
    let flat = sample_inventory().replace("battery_percent=88", "battery_percent=11");
    let discharging = DeviceFacts::parse(&flat).unwrap();
    assert!(!evaluate(&discharging, &index_for(&["3.28.0.164"])).may_install());

    let charging =
        DeviceFacts::parse(&flat.replace("battery_status=Discharging", "battery_status=Charging"))
            .unwrap();
    assert!(evaluate(&charging, &index_for(&["3.28.0.164"])).may_install());
}

#[test]
fn an_android_device_is_told_to_boot_stock_first() {
    let running_android = DeviceFacts::parse(
        &sample_inventory().replace("android_present=no", "android_present=yes"),
    )
    .unwrap();
    let preflight = evaluate(&running_android, &index_for(&["3.28.0.164"]));
    assert!(!preflight.may_install());
    assert!(preflight
        .checks
        .iter()
        .any(|check| check.id == "stock_running" && check.status == Status::Blocked));
}

#[test]
fn insufficient_space_blocks() {
    let full = DeviceFacts::parse(
        &sample_inventory().replace("home_free_bytes=27000000000", "home_free_bytes=900000000"),
    )
    .unwrap();
    let preflight = evaluate(&full, &index_for(&["3.28.0.164"]));
    assert!(!preflight.may_install());
    assert!(preflight
        .checks
        .iter()
        .any(|check| check.id == "home_space" && check.status == Status::Blocked));
}

#[test]
fn exact_existing_userdata_is_credited_but_still_leaves_headroom() {
    let release = release_for("3.28.0.164");
    let reused = DeviceFacts::parse(
        &sample_inventory()
            .replace("home_free_bytes=27000000000", "home_free_bytes=5000000000")
            .replace(
                "reusable_android_data_channel=",
                "reusable_android_data_channel=android13",
            )
            .replace(
                "reusable_android_data_bytes=0",
                &format!("reusable_android_data_bytes={}", release.data_bytes),
            ),
    )
    .unwrap();
    let preflight = evaluate(
        &reused,
        &ReleaseIndex {
            schema: SUPPORTED_SCHEMA,
            releases: vec![release.clone()],
        },
    );
    assert!(preflight.may_install());
    assert_eq!(
        release.required_free_home_bytes(&reused),
        release.required_home_bytes() - release.data_bytes
    );

    let wrong_size = DeviceFacts::parse(
        &sample_inventory()
            .replace("home_free_bytes=27000000000", "home_free_bytes=5000000000")
            .replace(
                "reusable_android_data_channel=",
                "reusable_android_data_channel=android13",
            )
            .replace(
                "reusable_android_data_bytes=0",
                "reusable_android_data_bytes=1",
            ),
    )
    .unwrap();
    assert!(!evaluate(
        &wrong_size,
        &ReleaseIndex {
            schema: SUPPORTED_SCHEMA,
            releases: vec![release],
        },
    )
    .may_install());
}

#[test]
fn leftover_userdata_is_settled_before_anything_is_downloaded_or_written() {
    let plan = install_plan(&facts(), &release_for("3.28.0.164"));
    assert!(matches!(plan.steps[0], Step::Rebind { .. }));
    let Step::SettleExistingAndroidStorage {
        destination,
        size_bytes,
        replace,
    } = &plan.steps[1]
    else {
        panic!("leftover Android userdata must be settled directly after the first re-check")
    };
    assert_eq!(
        destination,
        "/home/root/.local/share/remarkable-android/android13/android-data.ext4"
    );
    assert_eq!(*size_bytes, release_for("3.28.0.164").data_bytes);
    assert!(
        !replace,
        "app data is never deleted unless the user chose that"
    );
    // Nothing that costs time or changes a root may come first.
    for early in [
        plan.steps
            .iter()
            .position(|step| matches!(step, Step::Download { .. })),
        plan.steps
            .iter()
            .position(|step| matches!(step, Step::BackupSlot { .. })),
        plan.steps
            .iter()
            .position(|step| matches!(step, Step::PrepareStock { .. })),
        plan.steps
            .iter()
            .position(|step| matches!(step, Step::CloneStockRoot { .. })),
    ]
    .into_iter()
    .flatten()
    {
        assert!(early > 1);
    }
    // Creation keeps its place after the runtime files, and the plan still
    // has exactly one of each storage step.
    let create = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::CreateAndroidStorage { .. }))
        .unwrap();
    let assets = plan
        .steps
        .iter()
        .rposition(|step| matches!(step, Step::InstallRuntimeAsset { .. }))
        .unwrap();
    assert!(create > assets);
    assert_eq!(
        plan.steps
            .iter()
            .filter(|step| matches!(step, Step::SettleExistingAndroidStorage { .. }))
            .count(),
        1
    );
    assert!(plan.steps[1].is_destructive());
    assert!(crate::remote::requires_confirmation(&plan.steps[1]));
    assert!(plan
        .summary
        .contains("checked, repaired if needed, and kept"));
    assert_eq!(
        plan,
        crate::install_plan_with(
            &facts(),
            &release_for("3.28.0.164"),
            crate::InstallOptions::default()
        )
    );
}

#[test]
fn replacing_leftover_userdata_is_a_separate_explicit_choice() {
    let release = release_for("3.28.0.164");
    let mut tablet = facts();
    tablet.reusable_android_data_channel = release.runtime_channel.clone();
    tablet.reusable_android_data_bytes = release.data_bytes;
    let keep = install_plan(&tablet, &release);
    let replace = crate::install_plan_with(
        &tablet,
        &release,
        crate::InstallOptions {
            replace_android_data: true,
        },
    );
    assert!(matches!(
        replace.steps[1],
        Step::SettleExistingAndroidStorage { replace: true, .. }
    ));
    assert_eq!(replace.steps[1].title(), "Remove existing Android app data");
    assert_eq!(keep.steps[1].title(), "Check existing Android app data");
    // A token shown for the keeping plan cannot confirm the deleting one.
    assert_ne!(keep.confirmation, replace.confirmation);
    assert!(replace.confirmation.starts_with("install-delete-app-data:"));
    assert!(replace.summary.contains("permanently deleted"));

    // The first re-check sees the tablet as inventoried; every later one
    // expects the file to be gone and needs room for a new one.
    let rebinds: Vec<_> = replace
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Rebind {
                expected,
                requirements,
            } => Some((expected, requirements)),
            _ => None,
        })
        .collect();
    assert_eq!(
        rebinds[0].0.reusable_android_data_channel,
        release.runtime_channel
    );
    assert_eq!(
        rebinds[0].1.required_home_bytes,
        release.required_home_bytes()
    );
    for (expected, requirements) in &rebinds[1..] {
        assert!(expected.reusable_android_data_channel.is_empty());
        assert_eq!(expected.reusable_android_data_bytes, 0);
        if !requirements.prepared_stock {
            assert_eq!(
                requirements.required_home_bytes,
                release.required_home_bytes()
            );
        }
    }
    // Keeping still credits the existing allocation, as before.
    let Step::Rebind { requirements, .. } = &keep.steps[0] else {
        panic!("an install starts with a re-check")
    };
    assert_eq!(
        requirements.required_home_bytes,
        release.required_home_bytes() - release.data_bytes
    );

    // A file reported from another channel is not the one this plan removes,
    // so the tablet keeps reporting it and the expectation must not change.
    let mut other_channel = tablet.clone();
    other_channel.reusable_android_data_channel = "android13-other".into();
    let plan = crate::install_plan_with(
        &other_channel,
        &release,
        crate::InstallOptions {
            replace_android_data: true,
        },
    );
    for step in &plan.steps {
        if let Step::Rebind { expected, .. } = step {
            assert_eq!(expected.reusable_android_data_channel, "android13-other");
        }
    }
}

#[test]
fn every_write_is_followed_by_a_read_back_check() {
    let plan = install_plan(&facts(), &release_for("3.28.0.164"));
    let seed = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::CloneStockRoot { .. }))
        .unwrap();
    assert!(matches!(
        plan.steps[seed + 1],
        Step::VerifyClonedRoot { .. }
    ));
    let normalize = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::NormalizeInactiveFilesystem { .. }))
        .unwrap();
    assert!(matches!(
        plan.steps[normalize + 1],
        Step::VerifyInactiveFilesystem { .. }
    ));
    let write = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::ComposeAndroidRoot { .. }))
        .unwrap();
    match &plan.steps[write + 1] {
        Step::VerifyComposedRoot {
            payload_artifact, ..
        } => {
            assert_eq!(payload_artifact, "host payload");
        }
        other => panic!("a write must be followed by verification, got {other:?}"),
    }
}

#[test]
fn inactive_root_backup_is_mandatory_and_precedes_the_write() {
    let plan = install_plan(&facts(), &release_for("3.28.0.164"));
    let backups: Vec<_> = plan
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| matches!(step, Step::BackupSlot { .. }))
        .collect();
    assert_eq!(backups.len(), 1, "only the inactive root is preserved");
    assert!(matches!(
        backups[0].1,
        Step::BackupSlot { slot, .. } if *slot == facts().target_slot()
    ));
    let first_root_write = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::CloneStockRoot { .. }))
        .unwrap();
    assert!(backups.iter().all(|(index, _)| *index < first_root_write));
}

#[test]
fn install_clones_only_the_inactive_slot_from_running_stock() {
    let facts = facts(); // running b, target a
    let plan = install_plan(&facts, &release_for("3.28.0.164"));
    let seed = plan
        .steps
        .iter()
        .find(|step| matches!(step, Step::CloneStockRoot { .. }))
        .unwrap();
    let Step::CloneStockRoot {
        target_slot,
        source_slot,
        target_partition,
        source_partition,
        ..
    } = seed
    else {
        unreachable!()
    };
    assert_eq!(*target_slot, facts.target_slot());
    assert_eq!(*source_slot, facts.running_slot);
    assert_eq!(
        target_partition,
        &facts.target_slot().root_partition(&facts.mmc_device)
    );
    assert_eq!(
        source_partition,
        &facts.running_slot.root_partition(&facts.mmc_device)
    );

    let seed_index = plan
        .steps
        .iter()
        .position(|step| std::ptr::eq(step, seed))
        .unwrap();
    let prepared_rebind = plan.steps[..seed_index]
        .iter()
        .rev()
        .find_map(|step| match step {
            Step::Rebind { requirements, .. } => Some(requirements.prepared_stock),
            _ => None,
        })
        .unwrap();
    assert!(prepared_rebind, "the updater is proven safe before seeding");

    let installed_environment = plan
        .steps
        .iter()
        .find_map(|step| match step {
            Step::ComposeAndroidRoot { device_env, .. } => Some(device_env),
            _ => None,
        })
        .expect("the install must write its slot-bound device environment");
    assert_eq!(
        installed_environment.get("RM_STOCK_KERNEL_RELEASE"),
        Some(&facts.kernel_release),
        "future recovery must retain the original stock kernel identity"
    );
}

#[test]
fn install_rechecks_track_only_the_target_identity_the_plan_has_written() {
    // Start from a reinstall to prove the transition is not accidentally
    // coupled to an initially empty inactive slot.
    let facts = facts_with_installed_android();
    let release = release_for("3.28.0.164");
    let plan = install_plan(&facts, &release);
    let clone = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::CloneStockRoot { .. }))
        .unwrap();
    let compose = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::ComposeAndroidRoot { .. }))
        .unwrap();
    let boot = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::BootAndroid { .. }))
        .unwrap();

    let Step::Rebind {
        expected: before_clone,
        ..
    } = &plan.steps[clone - 1]
    else {
        panic!("clone must be immediately preceded by a re-check")
    };
    assert!(before_clone.inactive_android_present);
    assert_eq!(before_clone.inactive_android_release_id, release.id);

    let stock_clone = plan.steps[clone + 1..compose]
        .iter()
        .find_map(|step| match step {
            Step::Rebind { expected, .. } => Some(expected),
            _ => None,
        })
        .expect("the cloned stock root must be re-checked before composition");
    assert!(!stock_clone.inactive_android_present);
    assert!(stock_clone.inactive_android_os_version.is_empty());
    assert!(stock_clone.inactive_android_quill_sha256.is_empty());
    assert!(stock_clone.inactive_android_runtime_channel.is_empty());
    assert!(stock_clone.inactive_android_release_id.is_empty());
    assert_eq!(stock_clone.inactive_android_stock_slot, None);
    assert_eq!(stock_clone.inactive_android_slot, None);
    assert!(stock_clone.inactive_android_device_family.is_empty());

    let installed = plan.steps[compose + 1..boot]
        .iter()
        .find_map(|step| match step {
            Step::Rebind { expected, .. } => Some(expected),
            _ => None,
        })
        .expect("the composed Android root must be re-checked before boot selection");
    assert!(installed.inactive_android_present);
    assert_eq!(
        installed.inactive_android_os_version,
        release.requires_base_os
    );
    assert_eq!(
        installed.inactive_android_quill_sha256,
        release.requires_quill_sha256
    );
    assert_eq!(
        installed.inactive_android_runtime_channel,
        release.runtime_channel
    );
    assert_eq!(installed.inactive_android_release_id, release.id);
    assert_eq!(
        installed.inactive_android_stock_slot,
        Some(facts.running_slot)
    );
    assert_eq!(installed.inactive_android_slot, Some(facts.target_slot()));
    assert_eq!(installed.inactive_android_device_family, release.device);
}

#[test]
fn the_slot_selection_happens_only_after_a_verified_write() {
    let plan = install_plan(&facts(), &release_for("3.28.0.164"));
    let verify = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::VerifyComposedRoot { .. }))
        .unwrap();
    let select = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::BootAndroid { .. }))
        .unwrap();
    assert!(verify < select, "never boot a slot we have not verified");
}

fn boot_profile_for(release: Release) -> crate::BootProfile {
    crate::BootProfile {
        payload_manifest: format!("{}  usr/sbin/rm-slotctl\n", release.slotctl.sha256),
        payload_permissions: "f 0 0 755 usr/sbin/rm-slotctl\n".into(),
        source_catalog_sha256: "a".repeat(64),
        release,
    }
}

#[test]
fn boot_only_flow_matches_and_verifies_the_existing_install_before_selection() {
    let facts = facts_with_installed_android();
    let release = release_for("3.28.0.164");
    let index = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![release.clone()],
    };
    assert_eq!(
        index.installed_android(&facts).map(|item| &item.id),
        Some(&release.id)
    );
    validate_android_boot(&facts, &release).expect("safe stock-to-Android boot");

    let plan = boot_android_plan(&facts, &boot_profile_for(release.clone()));
    assert_eq!(plan.kind, PlanKind::BootAndroid);
    assert!(plan.confirmation.starts_with("boot-android:"));
    assert!(!plan.steps.iter().any(|step| matches!(
        step,
        Step::Download { .. }
            | Step::StageSlotTool { .. }
            | Step::BackupSlot { .. }
            | Step::RestoreInactiveRoot { .. }
            | Step::CloneStockRoot { .. }
            | Step::NormalizeInactiveFilesystem { .. }
            | Step::ComposeAndroidRoot { .. }
            | Step::InstallRuntimeAsset { .. }
            | Step::CreateAndroidStorage { .. }
    )));
    assert_eq!(
        plan.steps
            .iter()
            .filter(|step| matches!(step, Step::VerifyInstalledAndroid { .. }))
            .count(),
        1
    );
    let verify = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::VerifyInstalledAndroid { .. }))
        .unwrap();
    let select = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::BootAndroid { .. }))
        .unwrap();
    assert!(verify < select);
    let Step::VerifyInstalledAndroid { device_env, .. } = &plan.steps[verify] else {
        unreachable!()
    };
    assert_eq!(
        device_env.get("RM_STOCK_KERNEL_RELEASE"),
        Some(&facts.kernel_release)
    );
    let RemoteOp::Exec { command } =
        remote_op(&plan.steps[verify], facts.running_slot, &facts.lpgpr_dir)
    else {
        unreachable!()
    };
    assert!(command.contains("Installations created before the recovery bridge"));
    assert!(command.matches("RM_STOCK_KERNEL_RELEASE").count() >= 2);
}

#[test]
fn prepared_android_boot_has_one_inventory_and_one_signed_audit() {
    let mut facts = facts_with_installed_android();
    facts.auto_update_enabled = false;
    facts.updater_runtime_masked = true;
    facts.xovi_kill_switch = true;
    facts.swu_status = 0;
    let plan = boot_android_plan(&facts, &boot_profile_for(release_for("3.28.0.164")));
    assert_eq!(
        plan.steps
            .iter()
            .filter(|step| matches!(step, Step::Rebind { .. }))
            .count(),
        1
    );
    assert_eq!(
        plan.steps
            .iter()
            .filter(|step| matches!(step, Step::VerifyInstalledAndroid { .. }))
            .count(),
        1
    );
    assert!(!plan
        .steps
        .iter()
        .any(|step| matches!(step, Step::PrepareStock { .. })));
    assert!(matches!(
        plan.steps[0],
        Step::Rebind {
            requirements: RebindRequirements {
                prepared_stock: true,
                ..
            },
            ..
        }
    ));
}

#[test]
fn boot_only_flow_rejects_an_installation_for_the_wrong_slot_mapping() {
    let facts = DeviceFacts::parse(
        &sample_inventory()
            .replace("inactive_android_present=no", "inactive_android_present=yes")
            .replace(
                "inactive_android_os_version=",
                "inactive_android_os_version=3.28.0.164",
            )
            .replace(
                "inactive_android_quill_sha256=",
                "inactive_android_quill_sha256=3f76b7db328f7e16cde2d360ebe4a1db043a113cd2386d4c995cc4d25a0eeaec",
            )
            .replace(
                "inactive_android_runtime_channel=",
                "inactive_android_runtime_channel=android13",
            )
            .replace("inactive_android_stock_slot=", "inactive_android_stock_slot=a")
            .replace("inactive_android_slot=", "inactive_android_slot=b"),
    )
    .unwrap();
    let error = validate_android_boot(&facts, &release_for("3.28.0.164")).unwrap_err();
    assert!(error.contains("A/B mapping"), "{error}");
}

#[test]
fn boot_only_flow_audits_before_policy_changes_and_needs_no_install_space() {
    let mut facts = facts_with_installed_android();
    facts.updater_runtime_masked = false;
    facts.auto_update_enabled = true;
    facts.home_free_bytes = 0;
    let plan = boot_android_plan(&facts, &boot_profile_for(release_for("3.28.0.164")));
    let first_verify = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::VerifyInstalledAndroid { .. }))
        .unwrap();
    let prepare = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::PrepareStock { .. }))
        .unwrap();
    let final_rebind = plan
        .steps
        .iter()
        .rposition(|step| matches!(step, Step::Rebind { .. }))
        .unwrap();
    assert!(first_verify < prepare && prepare < final_rebind);
    assert_eq!(
        plan.steps
            .iter()
            .filter(|step| matches!(step, Step::VerifyInstalledAndroid { .. }))
            .count(),
        1
    );
    assert!(plan
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Rebind { requirements, .. } => Some(requirements.required_home_bytes),
            _ => None,
        })
        .all(|bytes| bytes == 0));
}

#[test]
fn confirmation_tokens_are_bound_to_device_and_slot() {
    let a = install_plan(&facts(), &release_for("3.28.0.164"));
    let other_device = DeviceFacts::parse(&sample_inventory().replace(
        "serial_hash=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "serial_hash=0000000000111111111122222222223333333333444444444455555555556666",
    ))
    .unwrap();
    let b = install_plan(&other_device, &release_for("3.28.0.164"));
    assert_ne!(a.confirmation, b.confirmation);
    assert!(a.confirmation.contains("slot-a"));
    assert!(a.confirmation.starts_with("install:"));
    assert!(update_stock_plan(&facts(), &index_for(&["3.29.0.0"]))
        .unwrap()
        .confirmation
        .starts_with("update:"));
}

#[test]
fn the_install_prepares_stock_when_update_guards_are_inactive() {
    let unmasked = DeviceFacts::parse(
        &sample_inventory().replace("updater_runtime_masked=yes", "updater_runtime_masked=no"),
    )
    .unwrap();
    let plan = install_plan(&unmasked, &release_for("3.28.0.164"));
    assert!(plan
        .steps
        .iter()
        .any(|step| matches!(step, Step::PrepareStock { .. })));
    // And the user is told why: an unmasked updater can overwrite the Android slot.
    let preflight = evaluate(&unmasked, &index_for(&["3.28.0.164"]));
    let warning = preflight
        .checks
        .iter()
        .find(|check| check.id == "stock_prepared")
        .unwrap();
    assert_eq!(warning.status, Status::Blocked);
    assert!(
        preflight.may_install(),
        "the remedy is inside the confirmed plan"
    );
}

#[test]
fn the_install_does_not_reprepare_stock_when_every_guard_is_active() {
    let prepared = facts();
    let plan = install_plan(&prepared, &release_for("3.28.0.164"));
    assert!(!plan
        .steps
        .iter()
        .any(|step| matches!(step, Step::PrepareStock { .. })));
    let seed = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::CloneStockRoot { .. }))
        .unwrap();
    assert!(matches!(
        &plan.steps[seed - 1],
        Step::Rebind {
            requirements: RebindRequirements {
                prepared_stock: true,
                ..
            },
            ..
        }
    ));
}

#[test]
fn the_update_path_re_enables_the_updater_and_stays_on_the_stock_slot() {
    let facts = facts();
    let plan = update_stock_plan(&facts, &index_for(&["3.29.0.0"])).unwrap();
    assert_eq!(plan.kind, PlanKind::UpdateStock);
    assert!(plan
        .steps
        .iter()
        .any(|step| matches!(step, Step::UnmaskUpdater)));
    // It must never write a partition: the vendor updater does that itself.
    assert!(!plan
        .steps
        .iter()
        .any(|step| matches!(step, Step::ComposeAndroidRoot { .. })));
    assert!(!plan
        .steps
        .iter()
        .any(|step| matches!(step, Step::BootAndroid { .. })));
}

#[test]
fn recovery_restores_only_the_inactive_root_and_reads_it_back() {
    let facts = facts();
    let plan = crate::restore_plan(&facts, std::path::PathBuf::from("/backup/primary"));
    assert_eq!(plan.kind, PlanKind::Restore);
    assert!(plan.confirmation.starts_with("restore:"));
    let write = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::RestoreInactiveRoot { .. }))
        .unwrap();
    let Step::RestoreInactiveRoot {
        partition,
        source_slot,
        slot,
        ..
    } = &plan.steps[write]
    else {
        unreachable!()
    };
    assert_eq!(
        partition,
        &facts.target_slot().root_partition(&facts.mmc_device)
    );
    assert_ne!(partition, &facts.root_source);
    assert_eq!(
        source_slot, slot,
        "exact recovery uses the original slot image"
    );
    assert!(matches!(
        plan.steps[write + 1],
        Step::VerifyRestoredRoot { .. }
    ));
    assert!(!plan.steps.iter().any(|step| matches!(
        step,
        Step::BootAndroid { .. } | Step::RemoveAndroidRuntime { .. } | Step::RestoreStockPolicy
    )));
}

#[test]
fn uninstall_keeps_app_data_unless_deletion_is_explicit() {
    let facts = facts();
    for (action, delete) in [
        (crate::RecoveryAction::UninstallKeepData, false),
        (crate::RecoveryAction::UninstallDeleteData, true),
    ] {
        let plan = crate::uninstall_plan(&facts, action).unwrap();
        assert_eq!(plan.kind, PlanKind::Uninstall);
        assert!(plan.confirmation.starts_with("uninstall:"));
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            Step::CloneStockRoot { target_slot, source_slot, .. }
                if *target_slot == facts.target_slot() && *source_slot == facts.running_slot
        )));
        assert!(plan.steps.iter().any(|step| matches!(
            step,
            Step::RemoveAndroidRuntime { delete_user_data, .. } if *delete_user_data == delete
        )));
        let remove = plan
            .steps
            .iter()
            .position(|step| matches!(step, Step::RemoveAndroidRuntime { .. }))
            .unwrap();
        assert!(matches!(
            plan.steps.get(remove + 1),
            Some(Step::RestoreStockPolicy)
        ));
    }
}

#[test]
fn uninstall_runtime_deletion_is_confined_to_one_safe_channel() {
    let facts = facts();
    let plan = crate::uninstall_plan(&facts, crate::RecoveryAction::UninstallDeleteData).unwrap();
    let remove = plan
        .steps
        .iter()
        .find(|step| matches!(step, Step::RemoveAndroidRuntime { .. }))
        .unwrap();
    let crate::remote::RemoteOp::Exec { command } =
        crate::remote::remote_op(remove, facts.running_slot, &facts.lpgpr_dir)
    else {
        panic!("uninstall cleanup must be an audited command")
    };
    assert!(command.contains("/home/root/.local/share/remarkable-android/"));
    assert!(command.contains("*[!A-Za-z0-9_-]*"));
    assert!(!command.contains("rm -rf"));

    let policy = plan
        .steps
        .iter()
        .find(|step| matches!(step, Step::RestoreStockPolicy))
        .unwrap();
    let crate::remote::RemoteOp::Exec { command } =
        crate::remote::remote_op(policy, facts.running_slot, &facts.lpgpr_dir)
    else {
        panic!("stock-policy restore must be an audited command")
    };
    assert!(command.contains("pre-remarkable-android"));
    assert!(command.contains("disable.remarkable-android-owned"));
    assert!(!command.contains("cp "));
}

#[test]
fn uninstall_targets_each_models_data_for_both_stock_slots() {
    for (mut tablet, channel) in [(facts(), "android13"), (move_facts(), "android13-chiappa")] {
        for slot in [Slot::A, Slot::B] {
            tablet.running_slot = slot;
            tablet.selected_slot = slot;
            for recorded in [false, true] {
                tablet.inactive_android_runtime_channel = if recorded {
                    channel.into()
                } else {
                    String::new()
                };
                tablet.reusable_android_data_channel = if recorded {
                    channel.into()
                } else {
                    String::new()
                };
                for action in [
                    crate::RecoveryAction::UninstallKeepData,
                    crate::RecoveryAction::UninstallDeleteData,
                ] {
                    let plan = crate::uninstall_plan(&tablet, action).unwrap();
                    assert!(plan.steps.iter().any(|step| matches!(step,
                        Step::RemoveAndroidRuntime { runtime_root, delete_user_data }
                        if runtime_root == &format!("/home/root/.local/share/remarkable-android/{channel}")
                            && *delete_user_data == (action == crate::RecoveryAction::UninstallDeleteData)
                    )));
                }
            }
        }
    }
}

#[test]
fn uninstall_recovers_retained_move_data_even_without_an_android_marker() {
    let mut tablet = move_facts();
    tablet.reusable_android_data_channel = "android13-chiappa".into();
    assert!(!tablet.inactive_android_present);
    assert_eq!(
        crate::plan::uninstall_runtime_channel(&tablet).unwrap(),
        "android13-chiappa"
    );
    tablet.reusable_android_data_channel = "custom-android_14".into();
    assert_eq!(
        crate::plan::uninstall_runtime_channel(&tablet).unwrap(),
        "custom-android_14"
    );
    tablet.inactive_android_runtime_channel = "custom-android_14".into();
    assert!(crate::uninstall_plan(&tablet, crate::RecoveryAction::UninstallDeleteData).is_ok());
}

#[test]
fn uninstall_rejects_ambiguous_unsafe_and_wrong_model_channels_before_writes() {
    for channel in ["../notes", "android13", "foo/bar", ".", "x y", "x;rm"] {
        let mut tablet = move_facts();
        tablet.inactive_android_runtime_channel = channel.into();
        assert!(
            crate::uninstall_plan(&tablet, crate::RecoveryAction::UninstallDeleteData).is_err()
        );
    }
    let mut tablet = move_facts();
    tablet.inactive_android_runtime_channel = "android14-chiappa".into();
    tablet.reusable_android_data_channel = "android13-chiappa".into();
    assert!(crate::uninstall_plan(&tablet, crate::RecoveryAction::UninstallDeleteData).is_err());
    tablet = facts();
    tablet.reusable_android_data_channel = "android13-chiappa".into();
    assert!(crate::uninstall_plan(&tablet, crate::RecoveryAction::UninstallDeleteData).is_err());
    tablet = move_facts();
    tablet.inactive_android_device_family = "ferrari".into();
    assert!(crate::uninstall_plan(&tablet, crate::RecoveryAction::UninstallDeleteData).is_err());
    tablet.model = "unknown".into();
    assert!(crate::uninstall_plan(&tablet, crate::RecoveryAction::UninstallDeleteData).is_err());
    assert!(crate::uninstall_plan(&facts(), crate::RecoveryAction::RestoreOnly).is_err());
}

#[test]
fn manifest_rejects_unsafe_artifacts() {
    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0].host_payload.url = "http://example.invalid/image.bin".into();
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "plain http must be refused"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0].host_payload.sha256 = "NOTAHASH".into();
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "a bad digest must be refused"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0].host_payload.sha256 = "0".repeat(64);
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "the placeholder all-zero digest must never be publishable"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0].host_payload.size_bytes = u64::MAX;
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "unbounded artifact sizes must be refused before arithmetic"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0].host_payload.url = "https://example.invalid/image.bin?replacement=1".into();
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "query-bearing cache names must be refused"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0].host_payload.url = index.releases[0].runtime_rootfs.url.clone();
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "two artifacts may not alias one cache file"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0]
        .device_env
        .insert("PATH".into(), "/untrusted/bin".into());
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "release environment keys may not alter the root shell environment"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0]
        .device_env
        .insert("RM_UNSAFE".into(), "value; reboot".into());
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "release environment values may not carry shell syntax"
    );

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0]
        .device_env
        .insert("RM_ANDROID_GPU_MODE".into(), "etnaviv".into());
    let error = ReleaseIndex::parse(&serde_json::to_string(&index).unwrap())
        .expect_err("a runtime-rejected GPU mode must not be publishable");
    assert!(format!("{error}").contains("GPU mode"), "{error}");

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0]
        .device_env
        .remove("RM_ANDROID_KERNEL_RELEASE");
    let error = ReleaseIndex::parse(&serde_json::to_string(&index).unwrap())
        .expect_err("missing boot environment must not be publishable");
    assert!(format!("{error}").contains("boot-critical"), "{error}");

    let mut index = index_for(&["3.28.0.164"]);
    index.releases[0]
        .device_env
        .insert("RM_ANDROID_HOST_ADDRESS".into(), "192.168.250.1".into());
    let error = ReleaseIndex::parse(&serde_json::to_string(&index).unwrap())
        .expect_err("a host address without its prefix must not be publishable");
    assert!(format!("{error}").contains("network"), "{error}");

    let mut index = index_for(&["3.28.0.164"]);
    index.schema = 99;
    let text = serde_json::to_string(&index).unwrap();
    assert!(
        ReleaseIndex::parse(&text).is_err(),
        "an unknown schema must be refused rather than guessed at"
    );

    let mut document = serde_json::to_value(index_for(&["3.28.0.164"])).unwrap();
    document
        .as_object_mut()
        .unwrap()
        .insert("silently_ignored_policy".into(), serde_json::json!(true));
    assert!(
        ReleaseIndex::parse(&document.to_string()).is_err(),
        "unknown policy fields must not be silently ignored"
    );
}

#[test]
fn compiled_distribution_mode_uses_the_complete_artifact_directory() {
    assert_eq!(
        DistributionMode::from_compile_value(None),
        DistributionMode::Production
    );
    assert_eq!(
        DistributionMode::from_compile_value(Some("test")),
        DistributionMode::Test
    );
    assert_eq!(
        DistributionMode::parse("production").unwrap(),
        DistributionMode::Production
    );
    assert_eq!(
        DistributionMode::parse("test").unwrap(),
        DistributionMode::Test
    );
    assert!(DistributionMode::parse("testing").is_err());

    let mut production = release_for("3.27.3.0");
    place_installation_artifacts(&mut production, "3.27.3.0");
    assert_eq!(
        production.distribution_mode(),
        Some(DistributionMode::Production)
    );

    let mut test = release_for("3.27.3.0");
    place_installation_artifacts(&mut test, "3.27.3.0-test");
    // Corresponding source remains outside the withdrawable runtime folder.
    test.corresponding_source.as_mut().unwrap().url =
        "https://downloads.example/sources/corresponding-source.tar.gz".into();
    assert_eq!(test.distribution_mode(), Some(DistributionMode::Test));

    let production_index = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![test.clone(), production.clone()],
    }
    .for_distribution(DistributionMode::Production)
    .unwrap();
    assert_eq!(production_index.releases, vec![production.clone()]);

    let test_index = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![test.clone()],
    }
    .for_distribution(DistributionMode::Test)
    .unwrap();
    assert_eq!(test_index.releases, vec![test]);

    let source_url = production
        .corresponding_source
        .as_ref()
        .unwrap()
        .url
        .clone();
    let production_hashes = production
        .installation_artifacts()
        .map(|artifact| (artifact.sha256.clone(), artifact.size_bytes));
    let derived_index = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![production],
    }
    .for_distribution(DistributionMode::Test)
    .unwrap();
    let derived = &derived_index.releases[0];
    assert_eq!(derived.distribution_mode(), Some(DistributionMode::Test));
    assert!(derived
        .installation_artifacts()
        .iter()
        .all(|artifact| artifact.url.contains("/3.27.3.0-test/")));
    assert_eq!(
        derived
            .installation_artifacts()
            .map(|artifact| (artifact.sha256.clone(), artifact.size_bytes)),
        production_hashes,
        "test retargeting must preserve every authenticated byte constraint"
    );
    assert_eq!(
        derived.corresponding_source.as_ref().unwrap().url,
        source_url,
        "licence source remains outside the withdrawable test directory"
    );
}

#[test]
fn production_distribution_keeps_both_devices_and_exact_stock_boundaries() {
    let mut ferrari = release_for("3.28.0.172");
    let mut chiappa = release_for_move();
    chiappa.requires_base_os = "3.28.0.172".into();
    chiappa.id = "android13-chiappa-3.28.0.172".into();
    place_installation_artifacts(&mut ferrari, "3.28.0.172-paper-pro-release");
    place_installation_artifacts(&mut chiappa, "3.28.0.172-paper-pro-move-release");
    let mut test = ferrari.clone();
    test.id.push_str("-test");
    place_installation_artifacts(&mut test, "3.28.0.172-paper-pro-release-test");
    assert!(ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![test.clone()],
    }
    .for_distribution(DistributionMode::Production)
    .is_err());
    let selected = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![test, ferrari, chiappa],
    }
    .for_distribution(DistributionMode::Production)
    .unwrap();
    assert_eq!(selected.releases.len(), 2);
    for mut device in [facts(), move_facts()] {
        device.os_version = "3.28.0.172".into();
        let release = selected.installable(&device).unwrap();
        assert_eq!(Some(release.device.as_str()), device.device_family());
        assert!(evaluate(&device, &selected).may_install());
        let mut wrong = device.clone();
        wrong.os_version = "3.28.0.169".into();
        assert!(selected.installable(&wrong).is_none());
        wrong = device.clone();
        wrong.kernel_release.push_str("-mismatch");
        assert!(!evaluate(&wrong, &selected).may_install());
        wrong = device;
        wrong.quill_library_sha256 = "0".repeat(64);
        assert!(!evaluate(&wrong, &selected).may_install());
    }
}

#[test]
fn distribution_policy_rejects_mixed_or_misleading_artifact_paths() {
    let mut mixed = release_for("3.27.3.0");
    place_installation_artifacts(&mut mixed, "3.27.3.0-test");
    mixed.runtime_overlay.url =
        "https://downloads.example/releases/3.27.3.0/overlay.squashfs".into();
    assert_eq!(mixed.distribution_mode(), None);

    let mut misleading = release_for("3.27.3.0");
    place_installation_artifacts(&mut misleading, "3.27.3.0");
    misleading.host_payload.url =
        "https://downloads.example/releases/3.27.3.0/host-test.tar".into();
    assert_eq!(
        misleading.distribution_mode(),
        Some(DistributionMode::Production),
        "only the parent directory suffix defines a test release"
    );

    let error = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![mixed],
    }
    .for_distribution(DistributionMode::Test)
    .unwrap_err();
    assert!(format!("{error}").contains("ending in '-test'"), "{error}");
}

#[test]
fn published_release_envelopes_are_authenticated_and_revocable() {
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};

    let signing = SigningKey::from_bytes(&[7u8; 32]);
    let second = SigningKey::from_bytes(&[8u8; 32]);
    let third = SigningKey::from_bytes(&[9u8; 32]);
    let payload = serde_json::to_vec(&index_for(&["3.28.0.164"])).unwrap();
    let engine = base64::engine::general_purpose::STANDARD;
    let mut envelope = crate::SignedReleaseIndex {
        signature_schema: crate::manifest::SIGNATURE_SCHEMA,
        sequence: 7,
        issued_unix: 1_700_000_000,
        expires_unix: 1_800_000_000,
        payload_base64: engine.encode(&payload),
        signatures: vec![],
    };
    let message = envelope.signing_message(&payload);
    envelope.signatures = vec![
        crate::ReleaseSignature {
            key_id: "test-key-1".into(),
            signature_base64: engine.encode(signing.sign(&message).to_bytes()),
        },
        crate::ReleaseSignature {
            key_id: "test-key-2".into(),
            signature_base64: engine.encode(second.sign(&message).to_bytes()),
        },
    ];
    let mut keys = crate::TrustedReleaseKeys {
        schema: 2,
        threshold: 2,
        keys: vec![
            crate::TrustedReleaseKey {
                id: "test-key-1".into(),
                public_key_base64: engine.encode(signing.verifying_key().to_bytes()),
            },
            crate::TrustedReleaseKey {
                id: "test-key-2".into(),
                public_key_base64: engine.encode(second.verifying_key().to_bytes()),
            },
            crate::TrustedReleaseKey {
                id: "test-key-3".into(),
                public_key_base64: engine.encode(third.verifying_key().to_bytes()),
            },
        ],
        revoked: vec![],
    };
    let signed = serde_json::to_string(&envelope).unwrap();
    let trusted = serde_json::to_string(&keys).unwrap();
    let policy = CatalogTrustPolicy {
        minimum_sequence: 7,
        now_unix: 1_750_000_000,
    };
    assert!(crate::verify_signed_release_index(&signed, &trusted, policy).is_ok());

    let mut tampered: crate::SignedReleaseIndex = serde_json::from_str(&signed).unwrap();
    let mut changed = engine.decode(&tampered.payload_base64).unwrap();
    let changed_at = changed.len() - 2;
    changed[changed_at] ^= 1;
    tampered.payload_base64 = engine.encode(changed);
    assert!(crate::verify_signed_release_index(
        &serde_json::to_string(&tampered).unwrap(),
        &trusted,
        policy,
    )
    .is_err());

    let mut rewritten_sidecar: crate::SignedReleaseIndex = serde_json::from_str(&signed).unwrap();
    rewritten_sidecar.sequence = 8;
    assert!(crate::verify_signed_release_index(
        &serde_json::to_string(&rewritten_sidecar).unwrap(),
        &trusted,
        policy,
    )
    .is_err());

    let rollback_policy = CatalogTrustPolicy {
        minimum_sequence: 8,
        now_unix: 1_750_000_000,
    };
    assert!(crate::verify_signed_release_index(&signed, &trusted, rollback_policy).is_err());
    let expired_policy = CatalogTrustPolicy {
        minimum_sequence: 1,
        now_unix: 1_800_000_000,
    };
    assert!(crate::verify_signed_release_index(&signed, &trusted, expired_policy).is_err());

    keys.keys.retain(|key| key.id != "test-key-1");
    keys.revoked.push("test-key-1".into());
    assert!(crate::verify_signed_release_index(
        &signed,
        &serde_json::to_string(&keys).unwrap(),
        policy,
    )
    .is_err());
}

#[test]
fn trusted_release_threshold_requires_distinct_key_material() {
    use base64::Engine;
    use ed25519_dalek::SigningKey;

    let signing = SigningKey::from_bytes(&[71u8; 32]);
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(signing.verifying_key().to_bytes());
    let keys = crate::TrustedReleaseKeys {
        schema: 2,
        threshold: 2,
        keys: vec![
            crate::TrustedReleaseKey {
                id: "operator-one".into(),
                public_key_base64: encoded.clone(),
            },
            crate::TrustedReleaseKey {
                id: "operator-two".into(),
                public_key_base64: encoded,
            },
        ],
        revoked: vec![],
    };

    let error = crate::validate_trusted_release_keys(&keys).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate active public key material"),
        "{error}"
    );
}

#[test]
fn checked_in_release_example_matches_the_current_schema() {
    let example = include_str!("../../manifest/releases.example.json");
    let parsed = ReleaseIndex::parse(example).expect("release example must remain consumable");
    assert_eq!(parsed.schema, crate::manifest::SUPPORTED_SCHEMA);
    assert_eq!(parsed.releases[0].device_env, default_device_env());

    let signed = include_str!("../../manifest/releases.example.signed.json");
    let build: serde_json::Value =
        serde_json::from_str(include_str!("../../config/installer-build.example.json"))
            .expect("example build sidecar must be JSON");
    let keys = serde_json::to_string(&build["trusted_release_keys"])
        .expect("example trusted keys must serialize");
    let envelope: crate::SignedReleaseIndex = serde_json::from_str(signed).unwrap();
    let policy = CatalogTrustPolicy {
        minimum_sequence: 1,
        now_unix: envelope.issued_unix.saturating_add(1),
    };
    let authenticated = crate::verify_signed_release_index(signed, &keys, policy)
        .expect("signed release example must authenticate");
    assert_eq!(
        authenticated.index, parsed,
        "signed and plain examples diverged"
    );
}

#[test]
fn no_release_for_the_family_is_distinct_from_needing_an_update() {
    let empty = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![],
    };
    assert!(matches!(
        crate::classify_base(&empty, &facts()),
        BaseMatch::NoRelease { .. }
    ));
    assert!(matches!(
        crate::classify_base(&index_for(&["3.29.0.0"]), &facts()),
        BaseMatch::UpdateStockFirst { .. }
    ));
    assert!(matches!(
        crate::classify_base(&index_for(&["3.28.0.164"]), &facts()),
        BaseMatch::Ready { .. }
    ));
}

#[test]
fn stock_update_routing_compares_all_four_version_components_for_both_tablets() {
    for mut facts in [facts(), move_facts()] {
        let mut release = if facts.is_paper_pro_move() {
            release_for_move()
        } else {
            release_for("3.28.0.172")
        };
        release.requires_base_os = "3.28.0.172".into();
        let index = ReleaseIndex {
            schema: SUPPORTED_SCHEMA,
            releases: vec![release],
        };
        for (version, can_update) in [
            ("3.9.0.999", true),
            ("3.27.3.0", true),
            ("3.28.0.9", true),
            ("3.28.0.171", true),
            ("3.28.0.172", false),
            ("3.28.0.173", false),
            ("3.28.1.0", false),
            ("3.29.0.0", false),
            ("4.0.0.0", false),
            ("3.28.0", false),
            ("3.28.0.172.1", false),
            ("3.28.0.beta", false),
            ("3.28.0.-1", false),
            ("3.28.0.+1", false),
            ("3.28.0.4294967296", false),
        ] {
            facts.os_version = version.into();
            assert_eq!(
                matches!(
                    crate::classify_base(&index, &facts),
                    BaseMatch::UpdateStockFirst { .. }
                ),
                can_update,
                "{version}"
            );
            let preflight = evaluate(&facts, &index);
            assert_eq!(
                preflight
                    .checks
                    .iter()
                    .any(|c| matches!(c.remedy, Some(Remedy::UpdateStock { .. }))),
                can_update,
                "{version}"
            );
            assert_eq!(
                update_stock_plan(&facts, &index).is_ok(),
                can_update,
                "{version}"
            );
        }
        facts.os_version = "3.28.0.172".into();
        assert!(matches!(
            crate::classify_base(&index, &facts),
            BaseMatch::Ready { .. }
        ));
        facts.quill_library_sha256 = "0".repeat(64);
        assert!(matches!(
            crate::classify_base(&index, &facts),
            BaseMatch::IncompatibleAbi { .. }
        ));
        assert!(update_stock_plan(&facts, &index).is_err());
    }
}

#[test]
fn update_routing_skips_older_and_unknown_bases_and_other_device_families() {
    let mut index = index_for(&["3.27.0.0", "development", "3.29.0.0"]);
    let mut other_family = release_for_move();
    other_family.requires_base_os = "4.0.0.0".into();
    index.releases.insert(0, other_family);
    assert!(
        matches!(crate::classify_base(&index, &facts()), BaseMatch::UpdateStockFirst { needed_os, .. } if needed_os == "3.29.0.0")
    );
    index.releases.pop();
    assert!(matches!(
        crate::classify_base(&index, &facts()),
        BaseMatch::UnsupportedStock { .. }
    ));
    assert!(update_stock_plan(&facts(), &index).is_err());
    assert!(update_stock_plan(&facts(), &index_for(&[])).is_err());
}

#[test]
fn manual_stock_update_instructions_are_persistent_metadata_not_completed_steps() {
    let plan = update_stock_plan(&facts(), &index_for(&["3.29.0.0"])).unwrap();
    assert!(matches!(
        plan.steps.as_slice(),
        [Step::Rebind { .. }, Step::UnmaskUpdater]
    ));
    let guide = plan.stock_update.as_ref().unwrap();
    assert_eq!(guide.required_os, "3.29.0.0");
    assert!(guide.instructions[0].contains("Settings > General > Software"));
    assert!(guide.instructions[1].contains("exactly 3.29.0.0"));
    assert!(guide.instructions[1].contains("stop"));
    assert!(guide.instructions.last().unwrap().contains("Reconnect"));
    let serialized = serde_json::to_value(&plan).unwrap();
    assert_eq!(serialized["steps"].as_array().unwrap().len(), 2);
    assert_eq!(serialized["stock_update"]["required_os"], "3.29.0.0");
    assert_eq!(
        serde_json::from_value::<crate::Plan>(serialized).unwrap(),
        plan
    );
    assert!(install_plan(&facts(), &release_for("3.28.0.164"))
        .stock_update
        .is_none());
}

#[test]
fn stock_update_preparation_rejects_unsafe_tablet_state_in_the_core() {
    let index = index_for(&["3.29.0.0"]);
    for fault in 0..4 {
        let mut facts = facts();
        match fault {
            0 => facts.android_running = true,
            1 => facts.secure_boot_unlocked = false,
            2 => facts.root_read_only = false,
            _ => facts.selected_slot = facts.running_slot.other(),
        }
        assert!(update_stock_plan(&facts, &index).is_err());
    }
}

#[test]
fn every_remote_write_step_is_marked_destructive() {
    let unprepared = DeviceFacts::parse(
        &sample_inventory().replace("updater_runtime_masked=yes", "updater_runtime_masked=no"),
    )
    .unwrap();
    let plan = install_plan(&unprepared, &release_for("3.28.0.164"));
    let destructive: Vec<String> = plan
        .steps
        .iter()
        .filter(|step| step.is_destructive())
        .map(|step| step.title())
        .collect();
    assert!(destructive.contains(&"Prepare stock update safety".into()));
    assert!(destructive.contains(&"Clone stock slot b to inactive slot a".into()));
    assert!(destructive.contains(&"Prepare slot a filesystem".into()));
    assert!(destructive.contains(&"Build Android on slot a".into()));
    assert!(destructive.contains(&"Make Android slot a the default and boot it".into()));
    assert!(
        destructive.len() >= 7,
        "uploads and state changes are marked too"
    );
    // Reading the slot back must never be able to change it.
    assert!(!destructive.contains(&"Verify slot a".into()));
    assert!(!destructive.contains(&"Check stock baseline on slot a".into()));
    assert!(!destructive.contains(&"Verify slot a filesystem".into()));
}

#[test]
fn the_inventory_script_never_changes_persistent_state() {
    // A regression here would be a command that changes boot state while
    // pretending to inspect it. Tokenise rather than substring-match: "rm " is
    // a substring of "/sys/devices/platform -type f".
    const DESTRUCTIVE: [&str; 12] = [
        "dd",
        "rm",
        "mv",
        "cp",
        "tee",
        "mmc",
        "mkfs",
        "reboot",
        "shutdown",
        "fdisk",
        "parted",
        "blkdiscard",
    ];
    for line in crate::INVENTORY_SCRIPT.lines() {
        // This line only inventories command availability with `command -v`;
        // the listed words are data, not invocations.
        if line.trim_start().starts_with("for command in ") {
            continue;
        }
        for token in line.split(|c: char| c.is_whitespace() || ";|&()`".contains(c)) {
            let token = token.trim_start_matches(['"', '$', '\'']);
            assert!(
                !DESTRUCTIVE.contains(&token),
                "inventory script invokes '{token}'"
            );
        }
    }

    // The only redirection allowed is discarding stderr. Anything else could be
    // a write to /sys or /dev dressed up as a read.
    let mut rest = crate::INVENTORY_SCRIPT;
    while let Some(position) = rest.find('>') {
        let before = &rest[..position];
        assert!(
            before.ends_with('2'),
            "inventory script redirects output: ...{}",
            &rest[position.saturating_sub(24)..(position + 12).min(rest.len())]
        );
        assert!(
            rest[position..].starts_with(">/dev/null"),
            "inventory script redirects somewhere other than /dev/null"
        );
        rest = &rest[position + 1..];
    }

    // And it must not name the boot areas at all.
    for forbidden in ["mmcblk0boot", "partconf", "bootpart"] {
        assert!(
            !crate::INVENTORY_SCRIPT.contains(forbidden),
            "inventory script touches '{forbidden}'"
        );
    }
}

// --- remote operations -------------------------------------------------------

use crate::facts::Slot as S;
use crate::remote::{remote_op, RemoteOp, SLOTCTL_REMOTE_PATH};

fn ops_for_install() -> Vec<RemoteOp> {
    let facts = facts();
    install_plan(&facts, &release_for("3.28.0.164"))
        .steps
        .iter()
        .map(|step| remote_op(step, facts.running_slot, &facts.lpgpr_dir))
        .collect()
}

#[test]
fn no_remote_operation_ever_touches_a_boot_area() {
    let facts = facts();
    let mut all = ops_for_install();
    all.extend(
        update_stock_plan(&facts, &index_for(&["3.29.0.0"]))
            .unwrap()
            .steps
            .iter()
            .map(|step| remote_op(step, facts.running_slot, &facts.lpgpr_dir)),
    );
    all.extend(
        crate::uninstall_plan(&facts, crate::RecoveryAction::UninstallDeleteData)
            .unwrap()
            .steps
            .iter()
            .map(|step| remote_op(step, facts.running_slot, &facts.lpgpr_dir)),
    );
    for op in all {
        let text = serde_json::to_string(&op).unwrap();
        for forbidden in [
            "mmcblk0boot",
            "boot0",
            "boot1",
            "force_ro",
            "bootpart",
            "partconf",
        ] {
            assert!(!text.contains(forbidden), "{forbidden} in {text}");
        }
    }
}

#[test]
fn only_the_inactive_partition_is_ever_streamed_to() {
    let facts = facts();
    let mut operations = ops_for_install();
    operations.extend(
        crate::restore_plan(&facts, std::path::PathBuf::from("/backup/primary"))
            .steps
            .iter()
            .map(|step| remote_op(step, facts.running_slot, &facts.lpgpr_dir)),
    );
    let mut inactive_writes = 0;
    for op in operations {
        match op {
            RemoteOp::StreamToBlockDevice { partition, .. } => {
                inactive_writes += 1;
                assert_eq!(
                    partition,
                    facts.target_slot().root_partition("/dev/mmcblk0")
                );
                assert_ne!(partition, facts.running_slot.root_partition("/dev/mmcblk0"));
            }
            RemoteOp::CloneBlockDevice {
                source_partition,
                target_partition,
                ..
            } => {
                inactive_writes += 1;
                assert_eq!(
                    source_partition,
                    facts.running_slot.root_partition("/dev/mmcblk0")
                );
                assert_eq!(
                    target_partition,
                    facts.target_slot().root_partition("/dev/mmcblk0")
                );
            }
            _ => {}
        }
    }
    assert_eq!(
        inactive_writes, 2,
        "install clone and exact recovery each write only the inactive root"
    );
}

#[test]
fn slot_selection_goes_through_the_audited_tool_with_a_current_slot_guard() {
    let facts = facts(); // running slot b, so the target is a
    let op = remote_op(
        &Step::BootAndroid {
            device_family: "ferrari".into(),
            mmc_device: "/dev/mmcblk0".into(),
            stock_slot: S::B,
            android_slot: S::A,
            slotctl_sha256: "e".repeat(64),
            timeout_s: 1,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    );
    let RemoteOp::Exec { command } = op else {
        panic!("slot selection must be a command")
    };
    assert!(command.contains(SLOTCTL_REMOTE_PATH), "{command}");
    assert!(
        command.contains("--expected-current \"$stock_slot\""),
        "{command}"
    );
    assert!(command.contains("--target \"$android_slot\""), "{command}");
    assert!(command.contains("ferrari:b->a"), "{command}");
    assert!(command.contains("restore-running"), "{command}");
    assert!(command.contains("sleep 45"), "{command}");
    assert!(
        command.contains("printf '\\''2\\n'\\'' > \"$error_path\""),
        "{command}"
    );
    assert!(command.contains("= 2"), "{command}");
    assert!(command.contains("original_error_count"), "{command}");
    assert!(
        command.contains("\"$original_error_count\" > \"$error_path\""),
        "{command}"
    );
}

#[test]
fn stock_preparation_can_only_clear_supported_update_state() {
    let facts = facts();
    let RemoteOp::Exec { command } = remote_op(
        &Step::PrepareStock {
            mmc_device: facts.mmc_device.clone(),
            stock_slot: facts.running_slot,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    ) else {
        panic!("expected a command")
    };
    assert!(command.contains("swu_status"));
    assert!(
        command.contains("printf") && command.contains("0\\n"),
        "{command}"
    );
    assert!(command.contains("AutoUpdate=false"));
    assert!(command.contains("systemctl mask --runtime"));
    for armed in [r"printf '1\n'", r"printf '2\n'"] {
        assert!(!command.contains(armed), "{command}");
    }
}

#[test]
fn stock_preparation_masks_before_stopping_the_updater() {
    // Masking a running unit leaves it serving until the next boot, so a
    // stock update could still start during a stock session.
    let facts = facts();
    let RemoteOp::Exec { command } = remote_op(
        &Step::PrepareStock {
            mmc_device: facts.mmc_device.clone(),
            stock_slot: facts.running_slot,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    ) else {
        panic!("expected a command")
    };
    assert!(command.contains("systemctl mask"));
    assert!(command.contains("systemctl stop"));
    let mask_at = command.find("systemctl mask").unwrap();
    let stop_at = command
        .find("systemctl stop update-engine.service")
        .unwrap();
    assert!(mask_at < stop_at, "mask before stop so it cannot restart");
}

#[test]
fn stock_preparation_can_repair_a_partially_prepared_runtime() {
    let facts = facts();
    let RemoteOp::Exec { command } = remote_op(
        &Step::PrepareStock {
            mmc_device: facts.mmc_device.clone(),
            stock_slot: facts.running_slot,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    ) else {
        panic!("expected a command")
    };
    assert!(
        !command.contains("systemctl unmask"),
        "Never reopen an idle updater"
    );
    let guarded = command.find("if test \"$updater_blocked\" = 1").unwrap();
    let restart = command
        .find("systemctl restart update-engine.service")
        .unwrap();
    let final_mask = command
        .rfind("systemctl mask --runtime update-engine.service")
        .unwrap();
    assert!(guarded < restart && restart < final_mask, "{command}");
    assert!(command.contains("if test \"$updater_guard_needed\" = 1"));
    assert!(command.contains("inactive|failed)"));
    assert!(command.contains("RMPREPARE_STOCK_STAGE="));
}

#[test]
fn inspection_steps_do_not_report_as_writes() {
    let facts = facts();
    for step in [
        Step::Rebind {
            expected: Box::new(facts.clone()),
            requirements: RebindRequirements {
                required_home_bytes: 0,
                prepared_stock: false,
            },
        },
        Step::ConfirmAndroidHealthy {
            android_slot: S::A,
            timeout_s: 1,
        },
        Step::VerifyComposedRoot {
            slot: S::A,
            partition: "/dev/mmcblk0p2".into(),
            payload_artifact: "host payload".into(),
            payload_sha256: "1".repeat(64),
            enabled_units: vec!["rm-androidd.service".into()],
            required_paths: vec!["boot/fitImage".into()],
            android_slot_masks: vec![],
        },
        Step::VerifyInactiveRoot {
            slot: S::A,
            partition: "/dev/mmcblk0p2".into(),
            base_os: "3.28.0.164".into(),
            kernel_release: "6.12.49".into(),
            quill_sha256: "3".repeat(64),
            writers_artifact: "boot writers".into(),
            writers_sha256: "4".repeat(64),
        },
        Step::VerifyInactiveFilesystem {
            slot: S::A,
            partition: "/dev/mmcblk0p2".into(),
        },
    ] {
        let op = remote_op(&step, facts.running_slot, &facts.lpgpr_dir);
        assert!(!op.writes_device_state(), "{step:?} reported as a write");
    }
    let write = remote_op(
        &Step::BootAndroid {
            device_family: "ferrari".into(),
            mmc_device: "/dev/mmcblk0".into(),
            stock_slot: S::B,
            android_slot: S::A,
            slotctl_sha256: "e".repeat(64),
            timeout_s: 1,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    );
    assert!(write.writes_device_state());

    let normalize = remote_op(
        &Step::NormalizeInactiveFilesystem {
            slot: S::A,
            partition: "/dev/mmcblk0p2".into(),
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    );
    assert!(normalize.writes_device_state());

    let clone = remote_op(
        &Step::CloneStockRoot {
            source_slot: S::B,
            target_slot: S::A,
            source_partition: "/dev/mmcblk0p3".into(),
            target_partition: "/dev/mmcblk0p2".into(),
            size_bytes: facts.root_b_bytes,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    );
    assert!(clone.writes_device_state());
    let compare = remote_op(
        &Step::VerifyClonedRoot {
            source_slot: S::B,
            target_slot: S::A,
            source_partition: "/dev/mmcblk0p3".into(),
            target_partition: "/dev/mmcblk0p2".into(),
            size_bytes: facts.root_b_bytes,
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    );
    assert!(!compare.writes_device_state());
}

#[test]
fn inactive_root_audit_never_replays_the_journal_and_reads_the_stock_os_marker() {
    let facts = facts();
    let RemoteOp::Exec { command } = remote_op(
        &Step::VerifyInactiveRoot {
            slot: S::A,
            partition: "/dev/mmcblk0p2".into(),
            base_os: "3.28.0.164".into(),
            kernel_release: "6.12.49".into(),
            quill_sha256: "3".repeat(64),
            writers_artifact: "boot writers".into(),
            writers_sha256: "4".repeat(64),
        },
        facts.running_slot,
        &facts.lpgpr_dir,
    ) else {
        panic!("expected a command")
    };

    assert!(command.contains("mount -o ro,noload"));
    assert!(command.contains("^IMG_VERSION="));
    assert!(command.contains("/etc/os-release"));
    assert!(!command.contains("update.conf"));
}

#[test]
fn inactive_filesystem_repair_is_explicit_bounded_and_verified() {
    let facts = facts();
    let normalize = Step::NormalizeInactiveFilesystem {
        slot: S::A,
        partition: "/dev/mmcblk0p2".into(),
    };
    let RemoteOp::Exec { command } = remote_op(&normalize, facts.running_slot, &facts.lpgpr_dir)
    else {
        panic!("expected a command")
    };
    assert!(normalize.is_destructive());
    assert!(command.contains("e2fsck -fy"));
    assert!(command.contains("0|1"));
    assert!(command.contains("/dev/mmcblk[0-9]p2|/dev/mmcblk[0-9]p3"));
    assert!(command.contains("RMINSTALLER_FILESYSTEM_NORMALIZED"));

    let verify = Step::VerifyInactiveFilesystem {
        slot: S::A,
        partition: "/dev/mmcblk0p2".into(),
    };
    let RemoteOp::Exec { command } = remote_op(&verify, facts.running_slot, &facts.lpgpr_dir)
    else {
        panic!("expected a command")
    };
    assert!(!verify.is_destructive());
    assert!(command.contains("e2fsck -fn"));
    assert!(command.contains("RMINSTALLER_FILESYSTEM_VERIFIED"));

    let plan = install_plan(&facts, &release_for("3.28.0.164"));
    let first_baseline = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::VerifyInactiveRoot { .. }))
        .unwrap();
    let normalize_index = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::NormalizeInactiveFilesystem { .. }))
        .unwrap();
    let verify_index = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::VerifyInactiveFilesystem { .. }))
        .unwrap();
    let second_baseline = plan
        .steps
        .iter()
        .enumerate()
        .skip(verify_index + 1)
        .find_map(|(index, step)| matches!(step, Step::VerifyInactiveRoot { .. }).then_some(index))
        .unwrap();
    assert!(first_baseline < normalize_index);
    assert_eq!(verify_index, normalize_index + 1);
    assert_eq!(second_baseline, verify_index + 1);
}

#[test]
fn composed_android_root_masks_stock_failure_and_update_units() {
    let facts = facts();
    let plan = install_plan(&facts, &release_for("3.28.0.164"));
    let compose = plan
        .steps
        .iter()
        .find(|step| matches!(step, Step::ComposeAndroidRoot { .. }))
        .unwrap();
    let verify = plan
        .steps
        .iter()
        .find(|step| matches!(step, Step::VerifyComposedRoot { .. }))
        .unwrap();
    let RemoteOp::Exec {
        command: compose_command,
    } = remote_op(compose, facts.running_slot, &facts.lpgpr_dir)
    else {
        panic!("expected a compose command")
    };
    let RemoteOp::Exec {
        command: verify_command,
    } = remote_op(verify, facts.running_slot, &facts.lpgpr_dir)
    else {
        panic!("expected a verify command")
    };

    for unit in [
        "boot-reason-check.service",
        "boot-reason-check-shutdown.service",
        "rm-apply-ota.service",
        "rm-emergency.service",
        "rm-reset-boot-count.service",
        "rm-sanity.service",
        "rm-sanity.timer",
        "swupdate.service",
        "swupdate.socket",
        "swupdate-progress.service",
        "update-engine.service",
        "xovi-boot.service",
        "xovi-tripletap.service",
    ] {
        assert!(compose_command.contains(unit), "compose omitted {unit}");
        assert!(verify_command.contains(unit), "read-back omitted {unit}");
    }
    assert!(compose_command.contains("ln -sfn /dev/null"));
    assert!(verify_command.contains("readlink \"$path\"") && verify_command.contains("/dev/null"));
    assert!(verify_command.contains("mount -o ro,noload"));
    assert!(compose_command.contains("@RM_BOOT_STATE_SYSFS_DIR@"));
    assert!(compose_command.contains(&facts.lpgpr_dir));
    assert!(compose_command.contains("sed -i"));
    assert!(verify_command.contains(&facts.lpgpr_dir));
    assert!(verify_command.contains("rm-installer-oci-config.$$"));
    assert!(verify_command.contains("sha256sum -c -"));
    assert!(verify_command.contains("grep -v"));
}

#[test]
fn android_health_requires_each_unit_framework_ack_and_the_expected_slot() {
    let facts = facts();
    let step = Step::ConfirmAndroidHealthy {
        android_slot: S::A,
        timeout_s: 300,
    };
    let RemoteOp::Exec { command } = remote_op(&step, facts.running_slot, &facts.lpgpr_dir) else {
        panic!("expected a command")
    };

    assert!(!step.is_destructive());
    assert!(command.contains("rm-android-container.service"));
    assert!(!command.contains("rm-stock-next.service"));
    assert!(command.contains("rm-android-boot-success.service"));
    assert!(command.contains("rm-android-sessiond.service"));
    assert!(command.contains("systemctl is-active \"$unit\""));
    assert!(!command
        .contains("systemctl is-active rm-android-container rm-android-displayd rm-androidd"));
    assert!(command.contains("/run/remarkable-android/android-ready"));
    assert!(command.contains("/run/rm-session/state"));
    assert!(command.contains("device-smoke-test"));
    assert!(command.contains("/run/remarkable-android/gpu-status"));
    assert!(command.contains("RMINSTALLER_ANDROID_PENDING"));
    assert!(command.contains("/sys/devices/platform/lpgpr/root_part"));
    assert!(command.contains("RMINSTALLER_ANDROID_HEALTHY"));
}

// --- locally picked images -------------------------------------------------
//
// The escape hatch for installing an image that has not been published: the
// user points the app at files on their own disk. It must not become a way to
// weaken the published path.

fn local_release_for(base: &str) -> Release {
    Release {
        name: "Files on this computer".into(),
        id: "local".into(),
        requires_base_os: base.to_string(),
        requires_kernel_release: "6.12.49+git-imx8mm-ferrari-gf4c2ab7040e8".into(),
        requires_quill_sha256: "3f76b7db328f7e16cde2d360ebe4a1db043a113cd2386d4c995cc4d25a0eeaec"
            .into(),
        device: "ferrari".into(),
        host_payload: local_artifact(
            &"a".repeat(64),
            62_000_000,
            "remarkable-android-host-payload.tar",
        ),
        boot_writers: local_artifact(&"f".repeat(64), 4_096, "stock-boot-writers.sha256"),
        runtime_rootfs: local_artifact(&"b".repeat(64), 500_000_000, "redroid-rootfs.squashfs"),
        runtime_overlay: local_artifact(&"c".repeat(64), 44_000_000, "overlay.squashfs"),
        data_bytes: 8 * 1024 * 1024 * 1024,
        runtime_channel: "android13".into(),
        enabled_units: vec![
            "rm-android-displayd.service".into(),
            "rm-androidd.service".into(),
            "rm-android-container.service".into(),
        ],
        required_paths: vec!["boot/fitImage".into(), "usr/bin/runc".into()],
        android_slot_masks: vec![],
        slotctl: local_artifact(&"e".repeat(64), 1_300_000, "rm-slotctl"),
        corresponding_source: None,
        device_env: default_device_env(),
        notes: String::new(),
    }
}

#[test]
fn a_published_index_may_not_name_a_file_on_this_computer() {
    // Otherwise a manifest fetched over the network could aim the installer at
    // an arbitrary local path and skip every transport guarantee below it.
    let mut release = release_for("3.28.0.164");
    release.host_payload.local_path = Some(std::path::PathBuf::from("/tmp/evil.img"));
    let text = serde_json::to_string(&ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![release],
    })
    .unwrap();
    let error = ReleaseIndex::parse(&text).expect_err("a local path must be refused");
    assert!(format!("{error}").contains("computer"), "{error}");
}

#[test]
fn a_published_index_must_offer_exact_corresponding_source() {
    let mut release = release_for("3.28.0.164");
    release.corresponding_source = None;
    let text = serde_json::to_string(&ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![release],
    })
    .unwrap();
    let error = ReleaseIndex::parse(&text).expect_err("source offer must be mandatory");
    assert!(
        format!("{error}").contains("corresponding source"),
        "{error}"
    );
}

#[test]
fn a_local_index_still_requires_a_digest_and_a_size() {
    for spoil in [
        |release: &mut Release| release.host_payload.sha256 = "not a digest".into(),
        |release: &mut Release| release.host_payload.sha256 = "A".repeat(64),
        |release: &mut Release| release.host_payload.size_bytes = 0,
    ] {
        let mut release = local_release_for("3.28.0.164");
        spoil(&mut release);
        assert!(
            ReleaseIndex::from_local(vec![release]).is_err(),
            "a local index must hold the same digest and size rules"
        );
    }
}

#[test]
fn a_local_index_requires_every_artifact_to_have_a_file() {
    let mut release = local_release_for("3.28.0.164");
    release.slotctl.local_path = None;
    let error =
        ReleaseIndex::from_local(vec![release]).expect_err("a missing file must be refused");
    assert!(format!("{error}").contains("slotctl"), "{error}");
}

#[test]
fn a_local_index_does_not_need_https_urls() {
    // The url is only a label once the file is on disk; there is nothing to
    // fetch, so requiring TLS would be theatre.
    let index = ReleaseIndex::from_local(vec![local_release_for("3.28.0.164")])
        .expect("local files are a valid source");
    assert_eq!(index.schema, crate::manifest::SUPPORTED_SCHEMA);
    assert!(index.installable(&facts()).is_some());
}

#[test]
fn an_explicit_local_manifest_parses_with_local_artifact_paths() {
    let source = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![local_release_for("3.28.0.164")],
    };
    let text = serde_json::to_string(&source).unwrap();
    let parsed = ReleaseIndex::parse_local(&text).expect("explicit local files are accepted");
    assert_eq!(parsed, source);
    assert!(ReleaseIndex::parse(&text).is_err());
}

#[test]
fn a_local_image_is_carried_all_the_way_into_the_plan() {
    // The point of the whole path: the executor has to see the file, not a url
    // it would try to fetch.
    let facts = facts();
    let release = local_release_for(&facts.os_version);
    let plan = install_plan(&facts, &release);
    let sources: Vec<_> = plan
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Download { local_path, .. } => Some(local_path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(sources.len(), 5, "one per artifact");
    assert!(
        sources.iter().all(Option::is_some),
        "every artifact must reach the executor as a local file: {sources:?}"
    );
}

#[test]
fn a_local_step_is_not_described_as_a_download() {
    let step = Step::Download {
        artifact: "root image".into(),
        url: "android13-root-a.img".into(),
        sha256: "a".repeat(64),
        size_bytes: GIB4,
        local_path: Some(std::path::PathBuf::from("/tmp/android13-root-a.img")),
    };
    assert_eq!(step.title(), "Check root image");
    assert!(!step.is_destructive());
}

#[test]
fn bundled_boot_profiles_cover_both_devices_and_slots_without_downloads() {
    let profiles = crate::embedded_boot_profiles().unwrap();
    assert!(profiles
        .profiles
        .iter()
        .any(|p| p.release.device == "chiappa"));
    assert!(profiles
        .profiles
        .iter()
        .any(|p| p.release.device == "ferrari"));
    for profile in &profiles.profiles {
        for stock in [Slot::A, Slot::B] {
            let release = &profile.release;
            let mut facts = facts_with_installed_android();
            if release.device == "chiappa" {
                facts.model = "reMarkable Chiappa".into();
                facts.compatible = "fsl,imx93".into();
            }
            facts.running_slot = stock;
            facts.selected_slot = stock;
            facts.root_source = stock.root_partition(&facts.mmc_device);
            facts.root_a_mounted = stock == Slot::A;
            facts.root_b_mounted = stock == Slot::B;
            facts.inactive_android_stock_slot = Some(stock);
            facts.inactive_android_slot = Some(facts.target_slot());
            facts.inactive_android_release_id = release.id.clone();
            facts.inactive_android_os_version = release.requires_base_os.clone();
            facts.inactive_android_quill_sha256 = release.requires_quill_sha256.clone();
            facts.inactive_android_runtime_channel = release.runtime_channel.clone();
            facts.inactive_android_device_family = release.device.clone();
            let matched = profiles.installed(&facts).unwrap();
            let plan = boot_android_plan(&facts, matched);
            assert!(
                plan.steps.iter().all(|step| matches!(
                    step,
                    Step::Rebind { .. }
                        | Step::VerifyInstalledAndroid { .. }
                        | Step::PrepareStock { .. }
                        | Step::BootAndroid { .. }
                        | Step::ConfirmAndroidHealthy { .. }
                )),
                "boot must never download, install, back up, or rewrite Android"
            );
            assert!(plan.steps.iter().any(|step| matches!(step,
                Step::BootAndroid { stock_slot, android_slot, .. }
                if *stock_slot == stock && *android_slot == facts.target_slot()
            )));
            facts.inactive_android_slot = Some(stock);
            assert!(
                profiles.installed(&facts).is_err(),
                "never select stock as Android"
            );
            facts.inactive_android_slot = Some(facts.target_slot());
            facts.inactive_android_release_id = "unknown-release".into();
            assert!(
                profiles.installed(&facts).is_err(),
                "no implicit reinstall fallback"
            );
        }
    }
}

#[test]
fn offline_profile_rejects_incomplete_or_mismatched_slot_tool_data() {
    let mut profiles = crate::embedded_boot_profiles().unwrap();
    profiles.profiles[0].release.slotctl.sha256 = "a".repeat(64);
    assert!(crate::BootProfiles::parse(&serde_json::to_string(&profiles).unwrap()).is_err());
    let mut profiles = crate::embedded_boot_profiles().unwrap();
    profiles.profiles[0].payload_permissions.clear();
    assert!(crate::BootProfiles::parse(&serde_json::to_string(&profiles).unwrap()).is_err());
}

fn facts_on(os_version: &str) -> DeviceFacts {
    let mut facts = facts();
    facts.os_version = os_version.into();
    facts
}

#[test]
fn several_published_stock_bases_stay_installable_side_by_side() {
    // Support is additive: publishing a release for a newer stock base must not
    // take the older base away from tablets that are still on it.
    for order in [["3.28.0.172", "3.29.1.0"], ["3.29.1.0", "3.28.0.172"]] {
        let index = index_for(&order);
        ReleaseIndex::parse(&serde_json::to_string(&index).unwrap()).unwrap();
        for base in order {
            assert_eq!(
                crate::classify_base(&index, &facts_on(base)),
                BaseMatch::Ready {
                    release_id: format!("android13-{base}")
                },
                "{base} with catalog order {order:?}"
            );
            let selected = index.installable(&facts_on(base)).unwrap();
            assert_eq!(selected.requires_base_os, base);
        }
    }
}

#[test]
fn update_guidance_names_the_newest_reachable_base_in_any_catalog_order() {
    // The vendor updater only offers its current release. A tablet below every
    // published base, or between two of them, can therefore only reach the
    // newest one; pointing it at an older base would be a dead end.
    for order in [["3.28.0.172", "3.29.1.0"], ["3.29.1.0", "3.28.0.172"]] {
        let index = index_for(&order);
        for device_os in ["3.27.3.0", "3.28.0.164", "3.28.0.173", "3.29.0.153"] {
            assert_eq!(
                crate::classify_base(&index, &facts_on(device_os)),
                BaseMatch::UpdateStockFirst {
                    device_os: device_os.into(),
                    needed_os: "3.29.1.0".into(),
                    release_id: "android13-3.29.1.0".into(),
                },
                "{device_os} with catalog order {order:?}"
            );
        }
        // Newer than everything published, or not orderable: never guess.
        for device_os in ["3.29.1.1", "3.30.0.0", "3.29.1", "3.29.1.0-beta"] {
            assert!(
                matches!(
                    crate::classify_base(&index, &facts_on(device_os)),
                    BaseMatch::UnsupportedStock { .. }
                ),
                "{device_os} with catalog order {order:?}"
            );
        }
    }
}

#[test]
fn release_may_add_stock_unit_masks_but_only_plain_foreign_unit_names() {
    let mut release = release_for("3.29.1.0");
    release.android_slot_masks = vec!["mdm-software-force-restart.service".into()];
    let index = ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![release.clone()],
    };
    let text = serde_json::to_string(&index).unwrap();
    assert!(text.contains("\"android_slot_masks\":[\"mdm-software-force-restart.service\"]"));
    assert_eq!(ReleaseIndex::parse(&text).unwrap().releases[0], release);
    // A release without extra masks serializes exactly as before the field existed.
    assert!(!serde_json::to_string(&index_for(&["3.28.0.172"]))
        .unwrap()
        .contains("android_slot_masks"));

    for unsafe_mask in [
        "rm-android-container.service",
        "rm-androidd.service",
        "rm-inkd.service",
        "two words.service",
        "../escape.service",
        "sub/dir.service",
        "glob*.service",
        "quote'.service",
        ".service",
        "multi-user.target",
        "plain-name",
        "",
    ] {
        let mut bad = release.clone();
        bad.android_slot_masks = vec![unsafe_mask.into()];
        let text = serde_json::to_string(&ReleaseIndex {
            schema: SUPPORTED_SCHEMA,
            releases: vec![bad],
        })
        .unwrap();
        assert!(
            ReleaseIndex::parse(&text).is_err(),
            "accepted mask {unsafe_mask:?}"
        );
    }
    let mut duplicate = release.clone();
    duplicate.android_slot_masks = vec!["a.service".into(), "a.service".into()];
    let text = serde_json::to_string(&ReleaseIndex {
        schema: SUPPORTED_SCHEMA,
        releases: vec![duplicate],
    })
    .unwrap();
    assert!(ReleaseIndex::parse(&text).is_err());
}

#[test]
fn extra_masks_reach_composition_and_both_read_back_checks() {
    let mut release = release_for("3.28.0.164");
    release.android_slot_masks = vec!["mdm-software-force-restart.service".into()];
    let plan = install_plan(&facts(), &release);
    let mut seen = 0;
    for step in &plan.steps {
        let masks = match step {
            Step::ComposeAndroidRoot {
                android_slot_masks, ..
            }
            | Step::VerifyComposedRoot {
                android_slot_masks, ..
            } => android_slot_masks,
            _ => continue,
        };
        assert_eq!(masks, &release.android_slot_masks);
        let RemoteOp::Exec { command } =
            remote_op(step, facts().running_slot, "/sys/devices/platform/lpgpr")
        else {
            panic!("composition steps run a tablet script");
        };
        assert!(
            command.ends_with(" 'mdm-software-force-restart.service'"),
            "{command}"
        );
        seen += 1;
    }
    assert_eq!(seen, 2);

    // The tablet scripts mask and require the release's extra units together
    // with the fixed set, and a release without any behaves exactly as before.
    let source = include_str!("remote.rs");
    assert_eq!(
        source
            .matches("for masked in $android_slot_masks $extra_masks; do")
            .count(),
        3
    );
    assert_eq!(
        source
            .matches("for masked in $android_slot_masks; do")
            .count(),
        0
    );
    let plain = install_plan(&facts(), &release_for("3.28.0.164"));
    for step in &plain.steps {
        if let Step::ComposeAndroidRoot { .. } | Step::VerifyComposedRoot { .. } = step {
            let RemoteOp::Exec { command } =
                remote_op(step, facts().running_slot, "/sys/devices/platform/lpgpr")
            else {
                panic!("composition steps run a tablet script");
            };
            assert!(command.ends_with(" ''"), "{command}");
            assert!(!serde_json::to_string(step)
                .unwrap()
                .contains("android_slot_masks"));
        }
    }
}

#[test]
fn a_catalog_from_before_the_stock_base_matrix_asks_for_an_installer_update() {
    let mut index = index_for(&["3.28.0.172"]);
    index.schema = 4;
    let error = ReleaseIndex::parse(&serde_json::to_string(&index).unwrap()).unwrap_err();
    assert!(
        error.to_string().contains("Update the installer"),
        "{error}"
    );
    assert_eq!(SUPPORTED_SCHEMA, 5);
}
