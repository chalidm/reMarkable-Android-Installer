// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
fn main() {
    const COMMANDS: &[&str] = &[
        "connect",
        "forget_tablet_host_key",
        "refresh_facts",
        "load_releases",
        "open_corresponding_source",
        "open_project_link",
        "pick_backup_dir",
        "pick_restore_set",
        "pending_recovery",
        "open_active_log",
        "installer_build_identity",
        "host_power_environment",
        "export_diagnostic_log",
        "current_progress",
        "recovery_review_status",
        "report_progress_listener_failure",
        "preflight",
        "build_install_plan",
        "build_boot_plan",
        "build_update_plan",
        "build_recovery_plan",
        "restart_stock_for_recovery",
        "run_plan",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to generate the installer command permission manifest")
}
