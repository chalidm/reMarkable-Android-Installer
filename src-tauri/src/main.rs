#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami

//! Window, commands, and session state. All device rules come from
//! `rm-android-installer-core`, all transport and execution from
//! `rm-android-installer-runtime`; this crate only adapts them to a window.

use anyhow::{Context, Result};
use rand::RngExt;
use rm_android_installer_core as core;
use rm_android_installer_runtime::usage::{UsageClient, UsageOperation, UsageSignal};
use rm_android_installer_runtime::{
    download_https_text, verify_live_test_artifact, Auth, CancellationFlag, CatalogTrustStore,
    Device, DiagnosticLog, Executor, HostKeyTrustStore, InstallationWorkspace, JournalStore,
    PendingRecovery, ProgressSink, StepProgress, DEFAULT_HOST,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex as StdMutex,
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Mutex;

mod completion;
mod recovery_review;
#[cfg(test)]
mod trust_reset_tests;

const MAX_RELEASE_INDEX_BYTES: usize = 2 * 1024 * 1024;

fn build_identity_value() -> &'static str {
    option_env!("RM_INSTALLER_BUILD_ID").unwrap_or("source-build-unidentified")
}

fn distribution_mode() -> core::DistributionMode {
    core::installer_build_config().distribution_mode
}

/// Forwards executor progress to the window as `installer://step` events.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OperationProgress {
    run_id: String,
    sequence: u64,
    #[serde(flatten)]
    step: StepProgress,
}

struct TauriSink {
    usage: UsageOperation,
    app: AppHandle,
    progress: Arc<StdMutex<Option<OperationProgress>>>,
    diagnostics: DiagnosticLog,
    run_id: String,
    sequence: AtomicU64,
}

impl ProgressSink for TauriSink {
    fn on_usage(&self, signal: UsageSignal) {
        self.usage.record(signal);
    }
    fn on_step(&self, progress: StepProgress) {
        let progress = OperationProgress {
            run_id: self.run_id.clone(),
            sequence: self.sequence.fetch_add(1, Ordering::Relaxed) + 1,
            step: progress,
        };
        if let Ok(mut latest) = self.progress.lock() {
            *latest = Some(progress.clone());
        }
        if let Err(error) = self.app.emit("installer://step", progress) {
            self.diagnostics.record(
                "progress_event_emit_failed",
                serde_json::json!({ "error": error.to_string() }),
            );
        }
    }
}

#[derive(Default)]
struct Session {
    device: Option<Device>,
    facts: Option<core::DeviceFacts>,
    index: Option<core::ReleaseIndex>,
    prepared_plan: Option<PreparedPlan>,
    downloads_dir: Option<PathBuf>,
    backup_dir: Option<PathBuf>,
    restore_primary_set: Option<PathBuf>,
}

/// A reviewed operation is a single-use capability bound to the exact tablet
/// snapshot from which it was constructed. It is removed from session state
/// before any network or device work begins, including failed attempts.
struct PreparedPlan {
    id: String,
    plan: core::Plan,
    release_id: Option<String>,
    device_serial_hash: String,
    running_slot: core::Slot,
    selected_slot: core::Slot,
}

impl PreparedPlan {
    fn new(facts: &core::DeviceFacts, plan: core::Plan, release_id: Option<String>) -> Self {
        Self {
            id: format!("{:032x}", rand::rng().random::<u128>()),
            plan,
            release_id,
            device_serial_hash: facts.serial_hash.clone(),
            running_slot: facts.running_slot,
            selected_slot: facts.selected_slot,
        }
    }

    fn matches(&self, facts: &core::DeviceFacts) -> bool {
        self.device_serial_hash == facts.serial_hash
            && self.running_slot == facts.running_slot
            && self.selected_slot == facts.selected_slot
    }
}

struct AppState {
    session: Arc<Mutex<Session>>,
    cache_dir: PathBuf,
    state_dir: PathBuf,
    diagnostics: DiagnosticLog,
    cancellation: CancellationFlag,
    progress: Arc<StdMutex<Option<OperationProgress>>>,
    operation_running: Arc<AtomicBool>,
    host_trust: HostKeyTrustStore,
    recovery_reviews: recovery_review::Reviews,
}

struct OperationRunningGuard(Arc<AtomicBool>);

impl Drop for OperationRunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

const NO_TEST_PACKAGE_MESSAGE: &str = "No test package is currently available.";
const NOT_CONNECTED_MESSAGE: &str =
    "The tablet is no longer connected. Return to the first step and reconnect.";
const NO_PACKAGE_LIST_MESSAGE: &str =
    "No package list is available. Reload the package list and try again.";
const PACKAGE_SELECTION_EXPIRED_MESSAGE: &str =
    "The selected package is no longer available. Reload the package list and try again.";

fn error_chain_text(error: &anyhow::Error) -> String {
    error
        .chain()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Convert transport implementation details into a useful next action. The
/// complete error chain is recorded in the local diagnostic log before any of
/// these messages is returned to the window.
fn connection_user_message(error: &anyhow::Error) -> String {
    let detail = error_chain_text(error);
    if detail.contains("host key changed") || detail.contains("host-key pin") {
        "The tablet’s SSH identity changed, so the installer stopped before sending your password. If this tablet was factory-reset or this is a different tablet, use “Trust a different tablet” and reconnect."
            .into()
    } else if detail.contains("authentication")
        || detail.contains("ssh conversation")
        || detail.contains("permission denied")
        || detail.contains("rejected the credentials")
    {
        "Could not sign in to the tablet. If Android is currently on screen, use the dedicated “Switch to reMarkable” app only to open the same-slot reMarkable session and read its SSH password in Settings. Reconnect with that password; the installer can then verify and boot the untouched other slot itself. Otherwise check the SSH password and try again."
            .into()
    } else {
        "Could not connect to the tablet. Make sure it is awake and connected by USB, then try again."
            .into()
    }
}

fn inventory_user_message() -> String {
    "Connected to the tablet, but could not read its system information. Wake the tablet and try again."
        .into()
}

fn catalog_user_message(error: &core::ManifestError, mode: core::DistributionMode) -> String {
    match error {
        core::ManifestError::Distribution(_) if mode == core::DistributionMode::Test => {
            NO_TEST_PACKAGE_MESSAGE.into()
        }
        core::ManifestError::Distribution(_) => {
            "No installation package is currently available for this installer.".into()
        }
        core::ManifestError::UnsupportedSchema(_) => {
            "The available packages require a newer version of this installer.".into()
        }
        core::ManifestError::Malformed(_) | core::ManifestError::Authentication(_) => {
            "The available package list could not be verified. Please try again later.".into()
        }
    }
}

fn operation_user_message(error: &anyhow::Error) -> String {
    if error.chain().any(|cause| {
        cause.to_string() == rm_android_installer_runtime::host_sleep::HOST_SLEEP_ERROR
    }) {
        return rm_android_installer_runtime::host_sleep::HOST_SLEEP_ERROR.into();
    }
    let detail = error_chain_text(error);
    if detail.contains("cancelled because the installer window was closed") {
        return "The operation was cancelled. Reconnect to the tablet and use Recovery before trying again."
            .into();
    }
    if detail.contains("confirmation does not match") {
        return "The confirmation text did not match. No changes were made.".into();
    }
    if detail.contains("the restart into Android was not confirmed") {
        return "The tablet did not restart into Android: the connection ended before the restart was confirmed, and the reMarkable system is still running. Nothing else was changed. Check the cable and try again."
            .into();
    }
    // Leftover Android app data is settled before anything else is written,
    // so each of these stops with the tablet otherwise unchanged.
    if detail.contains("is damaged and could not be repaired automatically") {
        return "The Android app data left on this tablet by an earlier installation is damaged and could not be repaired automatically. Nothing else was changed. To install anyway, go back, choose \u{201c}Start with fresh Android storage\u{201d} and review the plan again. That permanently deletes those Android apps and data; reMarkable notebooks are not affected."
            .into();
    }
    if detail.contains("is not a storage file this release can reuse") {
        return "This tablet holds Android app data from an earlier installation that this release cannot reuse. Nothing else was changed. To install anyway, go back, choose \u{201c}Start with fresh Android storage\u{201d} and review the plan again. That permanently deletes those Android apps and data; reMarkable notebooks are not affected."
            .into();
    }
    if detail.contains("is in use by a running Android system") {
        return "Android app data on this tablet is in use. Restart the tablet into the reMarkable system, reconnect and try again. Nothing was changed."
            .into();
    }
    if detail.contains("could not be checked; it was left unchanged") {
        return "The Android app data left on this tablet could not be checked, so it was left unchanged and nothing else was changed. Reconnect the tablet and try again. Open the active log for technical details."
            .into();
    }
    if detail.contains("responsibility for device writes") {
        return "Confirm the device-write warning before starting.".into();
    }
    if detail.contains("download") || detail.contains("http") {
        return "The installation package could not be downloaded or verified. Check your internet connection and try again."
            .into();
    }
    if detail.contains("checksum")
        || detail.contains("digest")
        || detail.contains("tampered")
        || detail.contains("changed after it was verified")
    {
        return "A required file failed verification, so it was not used. Open the active log for technical details."
            .into();
    }
    if detail.contains("channel send")
        || detail.contains("ssh")
        || detail.contains("reconnect")
        || detail.contains("connection")
    {
        return "The connection to the tablet was interrupted. Leave it connected and use Recovery before trying again."
            .into();
    }
    if detail.contains("safety re-check")
        || detail.contains("battery fell")
        || detail.contains("no longer a clean")
        || detail.contains("identity changed")
    {
        return "A tablet safety check changed while the operation was running, so the installer stopped. Return to Checks before trying again."
            .into();
    }
    "The operation stopped before it could finish. Leave the tablet connected, use Recovery if offered, and open the active log for technical details."
        .into()
}

#[tauri::command]
fn current_progress(state: State<'_, AppState>) -> Result<Option<OperationProgress>, String> {
    state
        .progress
        .lock()
        .map(|progress| progress.clone())
        .map_err(|_| "the progress snapshot is unavailable".to_string())
}

#[tauri::command]
fn report_progress_listener_failure(state: State<'_, AppState>, message: String) {
    state.diagnostics.record(
        "progress_listener_registration_failed",
        serde_json::json!({ "error": message }),
    );
}

async fn inventory(device: &mut Device) -> Result<core::DeviceFacts> {
    let output = device.exec(core::INVENTORY_SCRIPT).await?;
    let text = output.ok()?.to_string();
    core::DeviceFacts::parse(&text).map_err(|error| anyhow::anyhow!(error.to_string()))
}

fn same_physical_tablet(before: &core::DeviceFacts, fresh: &core::DeviceFacts) -> bool {
    before.model == fresh.model
        && before.compatible == fresh.compatible
        && before.mmc_device == fresh.mmc_device
        && before.serial_hash == fresh.serial_hash
        && before.root_a_bytes == fresh.root_a_bytes
        && before.root_b_bytes == fresh.root_b_bytes
}

fn pending_recovery_matches_current_stock(
    facts: &core::DeviceFacts,
    pending: &PendingRecovery,
) -> bool {
    pending.device_id == facts.serial_hash.chars().take(12).collect::<String>()
        && pending.base_os == facts.os_version
        && pending.target_slot == facts.target_slot()
}

/// Recovery is commonly entered immediately after a failed operation, when
/// the session's original preflight snapshot is necessarily stale because the
/// installer may already have changed the inactive root or Android userdata.
/// Reconnect and inventory again before constructing a recovery plan. The plan
/// then binds to this fresh snapshot, while its first executor step repeats the
/// inventory and rejects any subsequent drift before a write.
async fn refresh_recovery_inventory(
    session: &mut Session,
    diagnostics: &DiagnosticLog,
    review: &recovery_review::Review,
) -> Result<core::DeviceFacts, String> {
    let before = session.facts.clone().ok_or(NOT_CONNECTED_MESSAGE)?;
    let tablet = session.device.as_mut().ok_or(NOT_CONNECTED_MESSAGE)?;
    diagnostics.record(
        "recovery_inventory_refresh_started",
        serde_json::json!({ "fresh_ssh_session": true }),
    );
    review.update("connecting");
    if let Err(error) = tablet.reconnect().await {
        diagnostics.record(
            "recovery_inventory_reconnect_failed",
            serde_json::json!({ "error": format!("{error:#}") }),
        );
        return Err(connection_user_message(&error));
    }
    review.update("reading_tablet");
    let fresh = match inventory(tablet).await {
        Ok(facts) => facts,
        Err(error) => {
            diagnostics.record(
                "recovery_inventory_refresh_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            return Err(inventory_user_message());
        }
    };
    if !same_physical_tablet(&before, &fresh) {
        diagnostics.record(
            "recovery_inventory_device_changed",
            serde_json::json!({
                "previous_device_id": before.serial_hash.chars().take(12).collect::<String>(),
                "fresh_device_id": fresh.serial_hash.chars().take(12).collect::<String>(),
            }),
        );
        return Err(
            "The connected tablet changed after the earlier operation. Reconnect the original tablet before using Recovery."
                .into(),
        );
    }
    let fresh = if !fresh.android_running {
        review.update("waiting_for_stock_boot");
        tablet
            .wait_for_stock_boot_acknowledgement_with_progress(
                &fresh,
                std::time::Duration::from_secs(120),
                &|| review.update("waiting_for_stock_boot"),
            )
            .await
            .map_err(|error| {
                diagnostics.record_error("recovery_stock_readiness_failed", &error);
                "Stock has not become ready for recovery. Let reMarkable finish starting, then try again. Open the active log for technical details.".to_string()
            })?
    } else {
        fresh
    };
    diagnostics.record(
        "recovery_inventory_refreshed",
        serde_json::json!({
            "running_slot": fresh.running_slot,
            "target_slot": fresh.target_slot(),
            "inactive_android_present": fresh.inactive_android_present,
            "android_userdata_present": !fresh.reusable_android_data_channel.is_empty(),
        }),
    );
    session.facts = Some(fresh.clone());
    Ok(fresh)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectResult {
    facts: core::DeviceFacts,
    host_fingerprint: Option<String>,
}

#[tauri::command]
async fn connect(
    state: State<'_, AppState>,
    host: String,
    password: String,
    initial_risk_acknowledged: bool,
) -> Result<ConnectResult, String> {
    if !initial_risk_acknowledged {
        return Err("Accept the device risks and usage counts before connecting".into());
    }
    if host != DEFAULT_HOST {
        return Err("This installer only connects through the tablet’s direct USB address.".into());
    }
    state
        .diagnostics
        .add_redaction(host.trim(), "<tablet-address>");
    state.diagnostics.add_secret(&password);
    state.diagnostics.record(
        "connection_started",
        serde_json::json!({
            "uses_default_host": host == "10.11.99.1",
            "authentication": "password"
        }),
    );
    let mut session = state.session.lock().await;
    let trusted_fingerprint = match state.host_trust.trusted_fingerprint(&host) {
        Ok(value) => value,
        Err(error) => {
            state
                .diagnostics
                .record_error("tablet_host_trust_read_failed", &error);
            return Err(
                "The saved tablet identity could not be verified. Open the active log for details."
                    .into(),
            );
        }
    };
    let auth = Auth::password(password);
    let connection = match trusted_fingerprint.as_deref() {
        Some(fingerprint) => Device::connect_pinned(&host, "root", auth, fingerprint).await,
        None => Device::connect(&host, "root", auth).await,
    };
    let mut tablet = match connection {
        Ok(tablet) => tablet,
        Err(error) => {
            state.diagnostics.record(
                "connection_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            return Err(connection_user_message(&error));
        }
    };
    tablet.set_diagnostics(state.diagnostics.clone());
    let facts = match inventory(&mut tablet).await {
        Ok(facts) => facts,
        Err(error) => {
            state.diagnostics.record(
                "inventory_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            return Err(inventory_user_message());
        }
    };
    let fingerprint = tablet.host_fingerprint.clone();
    let fingerprint_value = fingerprint.as_deref().ok_or_else(|| {
        "The tablet did not provide an SSH identity, so the installer stopped.".to_string()
    })?;
    if let Err(error) =
        state
            .host_trust
            .record_verified(&host, fingerprint_value, &facts.serial_hash)
    {
        state
            .diagnostics
            .record_error("tablet_host_trust_write_failed", &error);
        tablet.disconnect().await;
        return Err(
            "The tablet identity could not be saved safely, so the installer stopped before continuing."
                .into(),
        );
    }
    // A reconnect may target a different tablet or a different recovery
    // transaction. Never carry a manually selected restore folder across
    // connections; pending_recovery() will rehydrate the journal-owned path
    // for this exact tablet when one exists.
    session.restore_primary_set = None;
    session.facts = Some(facts.clone());
    session.device = Some(tablet);
    state.diagnostics.record(
        "inventory_received",
        serde_json::json!({
            "model": facts.model,
            "compatible": facts.compatible,
            "base_os": facts.os_version,
            "kernel_release": facts.kernel_release,
            "quill_sha256": facts.quill_library_sha256,
            "device_id": facts.serial_hash.chars().take(12).collect::<String>(),
            "running_slot": facts.running_slot,
            "selected_slot": facts.selected_slot,
            "root_read_only": facts.root_read_only,
            "battery_percent": facts.battery_percent,
            "battery_charging": facts.battery_charging,
            "home_free_bytes": facts.home_free_bytes,
        }),
    );
    Ok(ConnectResult {
        facts,
        host_fingerprint: fingerprint,
    })
}

#[tauri::command]
async fn forget_tablet_host_key(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    forget_tablet_host_key_with_confirmation(&state, async {
        // Enforce confirmation here: the dialog plugin's window.confirm shim
        // is asynchronous, and a frontend call must never bypass this decision.
        let (sender, receiver) = tokio::sync::oneshot::channel();
        app.dialog()
            .message(
                "Only continue if this tablet was factory-reset or you connected a different tablet. Forget the previously trusted SSH identity?",
            )
            .title("Forget the trusted tablet identity?")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Forget identity".into(),
                "Keep identity".into(),
            ))
            .show(move |confirmed| {
                let _ = sender.send(confirmed);
            });
        receiver.await.map_err(|_| {
            "Confirmation could not be completed. The tablet identity was not changed.".to_string()
        })
    })
    .await
}

async fn forget_tablet_host_key_with_confirmation(
    state: &AppState,
    confirmation: impl std::future::Future<Output = Result<bool, String>>,
) -> Result<bool, String> {
    if state.operation_running.load(Ordering::Acquire) {
        return Err("The tablet identity cannot be changed during an active operation.".into());
    }
    if !confirmation.await? {
        return Ok(false);
    }
    let mut session = state.session.lock().await;
    // An operation can start while the dialog is open or the session is locked.
    if state.operation_running.load(Ordering::Acquire) {
        return Err("The tablet identity cannot be changed during an active operation.".into());
    }
    if let Some(tablet) = session.device.as_mut() {
        tablet.disconnect().await;
    }
    *session = Session::default();
    let removed = state.host_trust.forget().map_err(|error| {
        state
            .diagnostics
            .record_error("tablet_host_trust_reset_failed", &error);
        "The saved tablet identity could not be reset. Open the active log for details.".to_string()
    })?;
    state.diagnostics.record(
        "tablet_host_trust_reset",
        serde_json::json!({ "previous_identity_removed": removed }),
    );
    Ok(true)
}

#[tauri::command]
async fn refresh_facts(state: State<'_, AppState>) -> Result<core::DeviceFacts, String> {
    let mut session = state.session.lock().await;
    let tablet = session.device.as_mut().ok_or(NOT_CONNECTED_MESSAGE)?;
    let facts = match inventory(tablet).await {
        Ok(facts) => facts,
        Err(error) => {
            state.diagnostics.record(
                "inventory_refresh_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            return Err(inventory_user_message());
        }
    };
    state.diagnostics.record(
        "inventory_refreshed",
        serde_json::json!({
            "running_slot": facts.running_slot,
            "selected_slot": facts.selected_slot,
            "battery_percent": facts.battery_percent,
            "home_free_bytes": facts.home_free_bytes,
        }),
    );
    session.facts = Some(facts.clone());
    Ok(facts)
}

#[tauri::command]
async fn load_releases(state: State<'_, AppState>) -> Result<core::ReleaseIndex, String> {
    let url = core::installer_build_config().release_index_url.clone();
    let mode = distribution_mode();
    state.diagnostics.add_redaction(&url, "<release-index-url>");
    state.diagnostics.record(
        "release_index_requested",
        serde_json::json!({
            "uses_default_source": true,
            "distribution_mode": mode.as_str(),
        }),
    );
    if !url.starts_with("https://") {
        state.diagnostics.record(
            "release_index_failed",
            serde_json::json!({ "error": "published release source was not HTTPS" }),
        );
        return Err("This installer is not configured with a valid package source.".into());
    }
    let text = match download_https_text(&url, MAX_RELEASE_INDEX_BYTES).await {
        Ok(text) => text,
        Err(error) => {
            state.diagnostics.record(
                "release_index_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            return Err(
                "Could not check for available packages. Check your internet connection and try again."
                    .into(),
            );
        }
    };
    let trust_store = CatalogTrustStore::new(&state.state_dir);
    let compiled_floor = core::installer_build_config().minimum_catalog_sequence;
    let minimum_sequence = match trust_store.minimum_sequence(compiled_floor) {
        Ok(sequence) => sequence,
        Err(error) => {
            state.diagnostics.record(
                "release_index_failed",
                serde_json::json!({ "error": format!("catalog trust state: {error:#}") }),
            );
            return Err(
                "The local package-verification state could not be read safely. Open the active log for details."
                    .into(),
            );
        }
    };
    let policy = match core::CatalogTrustPolicy::current(minimum_sequence) {
        Ok(policy) => policy,
        Err(error) => {
            state.diagnostics.record(
                "release_index_failed",
                serde_json::json!({ "error": error.to_string() }),
            );
            return Err("The package list could not be verified. Check this computer’s date and time, then try again.".into());
        }
    };
    let verified = match core::verify_signed_release_index(
        &text,
        &core::installer_build_config().trusted_release_keys_json(),
        policy,
    ) {
        Ok(verified) => verified,
        Err(error) => {
            state.diagnostics.record(
                "release_index_failed",
                serde_json::json!({ "error": error.to_string() }),
            );
            return Err(catalog_user_message(&error, mode));
        }
    };
    let catalog_sequence = verified.sequence;
    let catalog_key_ids = verified.key_ids.clone();
    let mut index = match verified.index.for_distribution(mode) {
        Ok(index) => index,
        Err(error) => {
            state.diagnostics.record(
                "release_index_failed",
                serde_json::json!({ "error": error.to_string() }),
            );
            return Err(catalog_user_message(&error, mode));
        }
    };
    if let Err(error) = trust_store.record_verified(catalog_sequence) {
        state.diagnostics.record(
            "release_index_failed",
            serde_json::json!({ "error": format!("catalog trust state: {error:#}") }),
        );
        return Err(
            "The verified package list could not be recorded safely. Open the active log for details."
                .into(),
        );
    }
    state.diagnostics.record(
        "release_index_authenticated",
        serde_json::json!({
            "signature": "ed25519",
            "key_ids": catalog_key_ids,
            "signature_threshold": core::installer_build_config().trusted_release_keys.threshold,
            "catalog_sequence": catalog_sequence,
            "minimum_sequence": minimum_sequence,
            "adjacent_checksum_files_trusted": false,
        }),
    );
    if mode == core::DistributionMode::Test {
        let mut active = Vec::with_capacity(index.releases.len());
        for release in index.releases {
            state.diagnostics.record(
                "test_release_probe_started",
                serde_json::json!({ "release_id": &release.id }),
            );
            match verify_live_test_artifact(&release.boot_writers).await {
                Ok(()) => {
                    state.diagnostics.record(
                        "test_release_probe_passed",
                        serde_json::json!({ "release_id": &release.id }),
                    );
                    active.push(release);
                }
                Err(error) => state.diagnostics.record(
                    "test_release_probe_failed",
                    serde_json::json!({
                        "release_id": &release.id,
                        "error": format!("{error:#}"),
                    }),
                ),
            }
        }
        index.releases = active;
        if index.releases.is_empty() {
            let message = NO_TEST_PACKAGE_MESSAGE;
            state.diagnostics.record(
                "release_index_failed",
                serde_json::json!({ "error": message }),
            );
            return Err(message.into());
        }
    }
    state.diagnostics.record(
        "release_index_loaded",
        serde_json::json!({
            "distribution_mode": mode.as_str(),
            "release_count": index.releases.len(),
            "release_ids": index.releases.iter().map(|release| &release.id).collect::<Vec<_>>(),
        }),
    );
    let mut session = state.session.lock().await;
    session.index = Some(index.clone());
    session.prepared_plan = None;
    Ok(index)
}

fn corresponding_source_url(
    index: &core::ReleaseIndex,
    release_id: &str,
) -> Result<String, String> {
    let release = index
        .releases
        .iter()
        .find(|release| release.id == release_id)
        .ok_or_else(|| PACKAGE_SELECTION_EXPIRED_MESSAGE.to_string())?;
    release
        .corresponding_source
        .as_ref()
        .map(|source| source.url.clone())
        .ok_or_else(|| "Source code is not available for this package.".to_string())
}

/// Opens only the corresponding-source URL taken from the verified signed
/// index held by the Rust session. The frontend supplies a release id, never
/// an arbitrary URL, so compromised UI content cannot turn this into a
/// general-purpose system-browser launcher.
#[tauri::command]
async fn open_corresponding_source(
    app: AppHandle,
    state: State<'_, AppState>,
    release_id: String,
) -> Result<(), String> {
    let url = {
        let session = state.session.lock().await;
        let index = session
            .index
            .as_ref()
            .ok_or_else(|| NO_PACKAGE_LIST_MESSAGE.to_string())?;
        corresponding_source_url(index, &release_id)?
    };
    if let Err(error) = app.opener().open_url(url, None::<&str>) {
        state.diagnostics.record(
            "corresponding_source_open_failed",
            serde_json::json!({ "error": error.to_string(), "release_id": &release_id }),
        );
        return Err("Could not open the source download in your browser. Please try again.".into());
    }
    state.diagnostics.record(
        "corresponding_source_opened",
        serde_json::json!({ "release_id": release_id }),
    );
    Ok(())
}

/// Open one of the two fixed public project pages. The UI supplies a short
/// identifier rather than a URL, so frontend content cannot turn this command
/// into an unrestricted browser launcher.
#[tauri::command]
fn open_project_link(
    app: AppHandle,
    state: State<'_, AppState>,
    destination: String,
) -> Result<(), String> {
    let links = &core::installer_build_config().project_links;
    let url = match destination.as_str() {
        "github" => links.github.as_str(),
        "website" => links.website.as_str(),
        _ => return Err("Could not open that project page.".into()),
    };
    if let Err(error) = app.opener().open_url(url, None::<&str>) {
        state.diagnostics.record(
            "project_link_open_failed",
            serde_json::json!({ "error": error.to_string(), "destination": &destination }),
        );
        return Err("Could not open the project page in your browser. Please try again.".into());
    }
    state.diagnostics.record(
        "project_link_opened",
        serde_json::json!({ "destination": destination }),
    );
    Ok(())
}

/// Choose the folder that will hold the verified backup and all persistent
/// installation-session downloads and diagnostics.
#[tauri::command]
async fn pick_backup_dir(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose a folder for the backup and installation files")
        .pick_folder(move |chosen| {
            let _ = sender.send(chosen);
        });
    let Some(path) = receiver
        .await
        .map_err(|_| "the folder chooser closed unexpectedly".to_string())?
        .and_then(|chosen| chosen.into_path().ok())
    else {
        return Ok(None);
    };
    state
        .diagnostics
        .add_path_redaction(&path, "<backup-directory>");
    let workspace = match InstallationWorkspace::allocate(&path, &state.diagnostics.session_id()) {
        Ok(workspace) => workspace,
        Err(error) => {
            state.diagnostics.record(
                "installation_workspace_creation_failed",
                serde_json::json!({ "error": error.to_string() }),
            );
            return Err(
                "The installer could not prepare the selected folder. Choose another writable folder and try again."
                    .into(),
            );
        }
    };
    if let Err(error) = state.diagnostics.relocate(&workspace.logs) {
        state.diagnostics.record(
            "diagnostic_log_relocation_failed",
            serde_json::json!({ "error": format!("{error:#}") }),
        );
        return Err(
            "The installer could not prepare the selected folder. Choose another writable folder and try again."
                .into(),
        );
    }
    let mut session = state.session.lock().await;
    session.downloads_dir = Some(workspace.downloads);
    session.backup_dir = Some(workspace.backup);
    drop(session);
    state.diagnostics.record(
        "backup_destination_selected",
        serde_json::json!({
            "downloads_in_selected_folder": true,
            "diagnostics_in_selected_folder": true,
            "unique_run_folder": true,
        }),
    );
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Pick one of the exact backup-set directories containing inventory.json and
/// the inactive-root image for exact restore.
#[tauri::command]
async fn pick_restore_set(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose the stock-backup folder")
        .pick_folder(move |chosen| {
            let _ = sender.send(chosen);
        });
    let Some(path) = receiver
        .await
        .map_err(|_| "the folder chooser closed unexpectedly".to_string())?
        .and_then(|chosen| chosen.into_path().ok())
    else {
        return Ok(None);
    };
    state.diagnostics.add_path_redaction(&path, "<restore-set>");
    state.session.lock().await.restore_primary_set = Some(path.clone());
    state
        .diagnostics
        .record("restore_backup_set_selected", serde_json::json!({}));
    Ok(Some(path.to_string_lossy().into_owned()))
}

#[tauri::command]
async fn pending_recovery(state: State<'_, AppState>) -> Result<Option<PendingRecovery>, String> {
    let mut session = state.session.lock().await;
    let device_id = session
        .facts
        .as_ref()
        .map(|facts| facts.serial_hash.chars().take(12).collect::<String>());
    match JournalStore::new(&state.state_dir)
        .and_then(|store| store.latest_pending(device_id.as_deref()))
    {
        Ok(mut result) => {
            if let Some(pending) = result.as_mut() {
                // The transaction journal was synced before the first root
                // mutation and already owns the exact backup set created for
                // that run. Reuse it instead of making the user find it again.
                // The full device binding and image digest are still checked
                // by VerifyRestoreBackup before any restore write.
                session.restore_primary_set = None;
                if let Some(path) = pending.primary_backup_set.clone() {
                    if path.is_dir() {
                        state.diagnostics.add_path_redaction(&path, "<restore-set>");
                        session.restore_primary_set = Some(path);
                        state.diagnostics.record(
                            "recorded_recovery_backup_selected",
                            serde_json::json!({ "source": "transaction_journal" }),
                        );
                    } else {
                        // Do not enable Restore for a stale/moved path. The
                        // user can select the same backup at its new location.
                        pending.primary_backup_set = None;
                        state.diagnostics.record(
                            "recorded_recovery_backup_unavailable",
                            serde_json::json!({ "manual_selection_required": true }),
                        );
                    }
                }
            }
            Ok(result)
        }
        Err(error) => {
            state.diagnostics.record(
                "recovery_state_scan_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            Err("Could not read the saved recovery information. Open the active log for technical details."
                .into())
        }
    }
}

/// Open only the log file created for this process. No user-controlled path is
/// accepted, and the path itself does not need to be exposed in the sidebar.
#[tauri::command]
fn open_active_log(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let path = state.diagnostics.path();
    if let Err(error) = app
        .opener()
        .open_path(path.to_string_lossy().into_owned(), None::<&str>)
    {
        state.diagnostics.record(
            "diagnostic_log_open_failed",
            serde_json::json!({ "error": error.to_string() }),
        );
        return Err("Could not open the active log. Please try again.".into());
    }
    state
        .diagnostics
        .record("diagnostic_log_opened", serde_json::json!({}));
    Ok(())
}

#[tauri::command]
fn installer_build_identity() -> String {
    let mut identity = format!(
        "Installer {} · {}",
        env!("CARGO_PKG_VERSION"),
        build_identity_value()
    );
    if distribution_mode() == core::DistributionMode::Test {
        identity.push_str(" · TEST");
    }
    identity
}

#[tauri::command]
fn host_power_environment() -> Option<&'static str> {
    rm_android_installer_runtime::host_sleep::is_wsl()
        .then_some(rm_android_installer_runtime::host_sleep::WSL_WARNING)
}

#[tauri::command]
async fn export_diagnostic_log(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Save the redacted installer diagnostic log")
        .set_file_name("remarkable-android-installer-diagnostics.jsonl")
        .add_filter("JSON Lines", &["jsonl"])
        .save_file(move |chosen| {
            let _ = sender.send(chosen);
        });
    let Some(destination) = receiver
        .await
        .map_err(|_| "the save dialog closed unexpectedly".to_string())?
        .and_then(|chosen| chosen.into_path().ok())
    else {
        return Ok(None);
    };
    let source = state.diagnostics.path();
    if source == destination
        || (destination.exists()
            && std::fs::canonicalize(&source).ok() == std::fs::canonicalize(&destination).ok())
    {
        return Err("Choose a different location for the saved log.".into());
    }
    if let Err(error) = tokio::fs::copy(&source, &destination).await {
        state.diagnostics.record(
            "diagnostic_log_export_failed",
            serde_json::json!({ "error": error.to_string() }),
        );
        return Err(
            "Could not save the diagnostic log in that location. Choose another location and try again."
                .into(),
        );
    }
    state
        .diagnostics
        .record("diagnostic_log_exported", serde_json::json!({}));
    Ok(Some(destination.to_string_lossy().into_owned()))
}

#[tauri::command]
async fn preflight(state: State<'_, AppState>) -> Result<core::Preflight, String> {
    let session = state.session.lock().await;
    let facts = session.facts.as_ref().ok_or(NOT_CONNECTED_MESSAGE)?;
    let index = session.index.as_ref().ok_or(NO_PACKAGE_LIST_MESSAGE)?;
    let result = core::evaluate(facts, index);
    state.diagnostics.record(
        "preflight",
        serde_json::to_value(&result).unwrap_or_default(),
    );
    Ok(result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanRequest {
    release_id: String,
    /// The user's separate irreversible choice to delete Android app data
    /// left by an earlier installation instead of repairing and keeping it.
    #[serde(default)]
    replace_android_data: bool,
}

#[tauri::command]
async fn build_install_plan(
    state: State<'_, AppState>,
    request: PlanRequest,
) -> Result<core::Plan, String> {
    let mut session = state.session.lock().await;
    let facts = session.facts.clone().ok_or(NOT_CONNECTED_MESSAGE)?;
    let index = session.index.clone().ok_or(NO_PACKAGE_LIST_MESSAGE)?;
    let release = index
        .releases
        .iter()
        .find(|release| release.id == request.release_id)
        .ok_or(PACKAGE_SELECTION_EXPIRED_MESSAGE)?;

    // Refuse here too, not only in the UI: an image built on a different stock
    // base cannot drive this tablet's display.
    if facts.device_family() != Some(release.device.as_str())
        || release.requires_base_os != facts.os_version
        || release.requires_kernel_release != facts.kernel_release
        || release.requires_quill_sha256 != facts.quill_library_sha256
    {
        state.diagnostics.record(
            "install_package_compatibility_failed",
            serde_json::json!({
                "release_id": &release.id,
                "required_os": &release.requires_base_os,
                "device_os": &facts.os_version,
                "required_kernel": &release.requires_kernel_release,
                "device_kernel": &facts.kernel_release,
                "required_quill": &release.requires_quill_sha256,
                "device_quill": &facts.quill_library_sha256,
            }),
        );
        return Err("No available package supports this tablet's current stock software.".into());
    }
    if !core::evaluate(&facts, &index).may_install() {
        return Err(
            "The current safety checks block installation. Return to Checks and follow the listed steps."
                .into(),
        );
    }
    if session.backup_dir.is_none() {
        return Err("Choose a folder for the stock backup before continuing.".into());
    }
    let plan = core::install_plan_with(
        &facts,
        release,
        core::InstallOptions {
            replace_android_data: request.replace_android_data,
        },
    );
    state.diagnostics.record(
        "plan_built",
        serde_json::json!({
            "kind": plan.kind,
            "steps": plan.steps.len(),
            "release_id": &release.id,
            "replace_android_data": request.replace_android_data,
        }),
    );
    session.prepared_plan = Some(PreparedPlan::new(
        &facts,
        plan.clone(),
        Some(release.id.clone()),
    ));
    Ok(plan)
}

#[tauri::command]
async fn build_boot_plan(state: State<'_, AppState>) -> Result<core::Plan, String> {
    let mut session = state.session.lock().await;
    let facts = session.facts.clone().ok_or(NOT_CONNECTED_MESSAGE)?;
    let profiles = core::embedded_boot_profiles()?;
    let profile = profiles.installed(&facts)?;
    let release = &profile.release;
    let plan = core::boot_android_plan(&facts, profile);
    state.diagnostics.record(
        "plan_built",
        serde_json::json!({
            "kind": plan.kind,
            "steps": plan.steps.len(),
            "release_id": &release.id,
            "root_rewrite": false,
        }),
    );
    session.prepared_plan = Some(PreparedPlan::new(
        &facts,
        plan.clone(),
        Some(release.id.clone()),
    ));
    Ok(plan)
}

#[tauri::command]
async fn build_update_plan(state: State<'_, AppState>) -> Result<core::Plan, String> {
    let mut session = state.session.lock().await;
    session.prepared_plan = None;
    let facts = session.facts.clone().ok_or(NOT_CONNECTED_MESSAGE)?;
    if facts.android_running
        || !facts.secure_boot_unlocked
        || !facts.root_read_only
        || facts.selected_slot != facts.running_slot
    {
        state.diagnostics.record(
            "stock_update_plan_refused",
            serde_json::json!({ "reason": "tablet state did not satisfy the stock-update gates" }),
        );
        return Err("The tablet is not ready to prepare a stock update. Return to Checks and follow the listed steps."
            .into());
    }
    let index = session.index.as_ref().ok_or(NO_PACKAGE_LIST_MESSAGE)?;
    let plan = core::update_stock_plan(&facts, index)?;
    state.diagnostics.record(
        "plan_built",
        serde_json::json!({ "kind": plan.kind, "steps": plan.steps.len() }),
    );
    session.prepared_plan = Some(PreparedPlan::new(&facts, plan.clone(), None));
    Ok(plan)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryPlanRequest {
    review_id: String,
    uninstall: bool,
    delete_android_data: bool,
}

#[tauri::command]
fn recovery_review_status(
    state: State<'_, AppState>,
) -> Result<Option<recovery_review::Snapshot>, String> {
    // Never wait for the session mutex: that is what the review may be using.
    state.recovery_reviews.snapshot()
}

#[tauri::command]
async fn build_recovery_plan(
    state: State<'_, AppState>,
    request: RecoveryPlanRequest,
) -> Result<core::Plan, String> {
    if state.operation_running.load(Ordering::Acquire) {
        return Err("Wait for the current operation to finish before reviewing recovery.".into());
    }
    let review = state.recovery_reviews.begin(request.review_id.clone())?;
    state.diagnostics.record(
        "recovery_review_started",
        serde_json::json!({ "review_id": request.review_id, "timeout_seconds": recovery_review::REVIEW_TIMEOUT.as_secs() }),
    );
    let result = tokio::time::timeout(
        recovery_review::REVIEW_TIMEOUT,
        prepare_recovery_plan(&state, &request, &review),
    )
    .await;
    let (status, result) = match result {
        Ok(Ok(plan)) => ("succeeded", Ok(plan)),
        Ok(Err(error)) => ("failed", Err(error)),
        Err(_) => ("timed_out", Err(
            "Recovery review timed out after 3 minutes. No restore or uninstall has started. Keep the tablet awake and connected, then review again. Open the active log if it repeats.".into()
        )),
    };
    review.finish(status);
    state.diagnostics.record(
        "recovery_review_finished",
        serde_json::json!({ "review": state.recovery_reviews.snapshot().ok().flatten() }),
    );
    result
}

async fn prepare_recovery_plan(
    state: &AppState,
    request: &RecoveryPlanRequest,
    review: &recovery_review::Review,
) -> Result<core::Plan, String> {
    let _host_awake = rm_android_installer_runtime::HostSleepGuard::acquire(
        Some(&state.diagnostics),
        "recovery_review",
    )
    .await
    .map_err(|error| operation_user_message(&error))?;
    let mut session = state.session.lock().await;
    // Never leave an older reviewed plan runnable when this fresh recovery
    // review is refused or interrupted.
    session.prepared_plan = None;
    let facts = refresh_recovery_inventory(&mut session, &state.diagnostics, review).await?;
    review.update("checking_safety");
    if facts.android_running
        || !facts.secure_boot_unlocked
        || !facts.root_read_only
        || facts.selected_slot != facts.running_slot
        || facts.root_mounted(facts.target_slot())
    {
        state.diagnostics.record(
            "recovery_plan_refused",
            serde_json::json!({ "reason": "tablet state did not satisfy the recovery gates" }),
        );
        return Err("The tablet is not ready for recovery. Start stock reMarkable OS, then reconnect and try again."
            .into());
    }
    let device_id = facts.serial_hash.chars().take(12).collect::<String>();
    review.update("reading_recovery_records");
    let state_dir = state.state_dir.clone();
    // A slow local/backup disk must not block the status command or deadline.
    // This read-only worker cannot publish a plan if the review times out.
    let pending = match tokio::task::spawn_blocking(move || {
        JournalStore::new(&state_dir).and_then(|store| store.latest_pending(Some(&device_id)))
    })
    .await
    .map_err(|_| "The saved recovery information could not be read.")?
    {
        Ok(pending) => pending,
        Err(error) => {
            state.diagnostics.record(
                "recovery_state_scan_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            return Err("Could not read the saved recovery information. Open the active log for technical details."
                .into());
        }
    };
    if let Some(pending) = pending.as_ref() {
        if !pending_recovery_matches_current_stock(&facts, pending) {
            state.diagnostics.record(
                "recovery_plan_binding_failed",
                serde_json::json!({
                    "pending_target_slot": pending.target_slot,
                    "current_target_slot": facts.target_slot(),
                    "pending_base_os": pending.base_os,
                    "current_base_os": facts.os_version,
                }),
            );
            return Err(
                "The tablet is not running from the same stock system that anchored the interrupted operation. Start that stock system, reconnect, and try Recovery again."
                    .into(),
            );
        }
    }
    review.update("building_plan");
    let action = match (request.uninstall, request.delete_android_data) {
        (false, false) => core::RecoveryAction::RestoreOnly,
        (false, true) => return Err("App data can only be deleted when Android is removed.".into()),
        (true, false) => core::RecoveryAction::UninstallKeepData,
        (true, true) => core::RecoveryAction::UninstallDeleteData,
    };
    let plan = if action == core::RecoveryAction::RestoreOnly {
        let primary = session
            .restore_primary_set
            .clone()
            .ok_or("Choose the stock-backup folder before continuing.")?;
        core::restore_plan(&facts, primary)
    } else {
        core::uninstall_plan(&facts, action)?
    };
    state.diagnostics.record(
        "plan_built",
        serde_json::json!({
            "kind": plan.kind,
            "steps": plan.steps.len(),
            "delete_android_data": request.delete_android_data,
        }),
    );
    session.prepared_plan = Some(PreparedPlan::new(&facts, plan.clone(), None));
    Ok(plan)
}

/// The Android UI's dedicated switcher exposes Xochitl on the same composed
/// slot; it deliberately does not change A/B. Recovery may call this explicit
/// bridge to prove and boot the untouched stock slot before it constructs any
/// restore or uninstall plan.
#[tauri::command]
async fn restart_stock_for_recovery(
    state: State<'_, AppState>,
) -> Result<core::DeviceFacts, String> {
    let _host_awake = rm_android_installer_runtime::HostSleepGuard::acquire(
        Some(&state.diagnostics),
        "stock_recovery_reboot",
    )
    .await
    .map_err(|error| operation_user_message(&error))?;
    let mut session = state.session.lock().await;
    session.prepared_plan = None;
    let before = session.facts.clone().ok_or(NOT_CONNECTED_MESSAGE)?;
    let tablet = session.device.as_mut().ok_or(NOT_CONNECTED_MESSAGE)?;
    state.diagnostics.record(
        "stock_recovery_bridge_started",
        serde_json::json!({ "requires_same_slot_switch_first": true }),
    );
    if let Err(error) = tablet.reconnect().await {
        state
            .diagnostics
            .record_error("stock_recovery_bridge_reconnect_failed", &error);
        return Err(connection_user_message(&error));
    }
    let current = match inventory(tablet).await {
        Ok(facts) => facts,
        Err(error) => {
            state
                .diagnostics
                .record_error("stock_recovery_bridge_inventory_failed", &error);
            return Err(inventory_user_message());
        }
    };
    if !same_physical_tablet(&before, &current) {
        return Err(
            "The connected tablet changed. Reconnect the original tablet before using Recovery."
                .into(),
        );
    }
    if !current.android_running {
        let ready = tablet
            .wait_for_stock_boot_acknowledgement(&current, std::time::Duration::from_secs(120))
            .await
            .map_err(|error| {
                state.diagnostics.record_error("stock_recovery_readiness_failed", &error);
                "Stock has not become ready for recovery. Let reMarkable finish starting, then try again. Open the active log for technical details.".to_string()
            })?;
        session.facts = Some(ready.clone());
        return Ok(ready);
    }
    let fresh = match tablet
        .reboot_to_stock_for_recovery(&current, std::time::Duration::from_secs(240))
        .await
    {
        Ok(facts) => facts,
        Err(error) => {
            state
                .diagnostics
                .record_error("stock_recovery_bridge_failed", &error);
            return Err(
                "Could not restart the untouched stock system. Leave the tablet connected and open the active log for technical details."
                    .into(),
            );
        }
    };
    if fresh.running_slot != current.running_slot {
        UsageClient::configured().slot_switched();
    }
    session.facts = Some(fresh.clone());
    state.diagnostics.record(
        "stock_recovery_bridge_completed",
        serde_json::json!({ "running_slot": fresh.running_slot }),
    );
    Ok(fresh)
}

/// Runs the prepared plan. The executor reconnects across the reboot itself
/// (the tablet's address and credentials are stored in the Device), so by the
/// time this returns on success, Android has already reported healthy.
#[tauri::command]
async fn run_plan(
    app: AppHandle,
    state: State<'_, AppState>,
    run_id: String,
    confirmation: String,
    write_risk_acknowledged: bool,
) -> Result<completion::CompletedOperation, String> {
    if run_id.len() != 36 || !run_id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err("The operation progress identity is invalid. Restart the installer.".into());
    }
    if state
        .operation_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("Another tablet operation is already running.".into());
    }
    let _operation_guard = OperationRunningGuard(state.operation_running.clone());
    state.cancellation.reset();
    if let Ok(mut progress) = state.progress.lock() {
        *progress = None;
    }
    state
        .diagnostics
        .record("gui_plan_started", serde_json::json!({ "run_id": run_id }));
    let mut session = state.session.lock().await;
    let prepared = session.prepared_plan.take().ok_or(
        "The prepared operation is no longer available. Return to Checks and prepare it again.",
    )?;
    let facts = session.facts.clone().ok_or(NOT_CONNECTED_MESSAGE)?;
    if !prepared.matches(&facts) {
        state.diagnostics.record(
            "prepared_plan_binding_failed",
            serde_json::json!({ "plan_id": prepared.id }),
        );
        return Err(
            "The tablet state changed after confirmation. Return to Checks and prepare the operation again."
                .into(),
        );
    }
    state.diagnostics.record(
        "prepared_plan_consumed",
        serde_json::json!({ "plan_id": prepared.id }),
    );
    let plan = prepared.plan;
    let plan_release_id = prepared.release_id;
    if distribution_mode() == core::DistributionMode::Test && plan.kind == core::PlanKind::Install {
        let release_id = plan_release_id.as_ref().ok_or(NO_TEST_PACKAGE_MESSAGE)?;
        let release = session
            .index
            .as_ref()
            .and_then(|index| {
                index
                    .releases
                    .iter()
                    .find(|release| &release.id == release_id)
            })
            .ok_or(NO_TEST_PACKAGE_MESSAGE)?;
        state.diagnostics.record(
            "test_release_execution_probe_started",
            serde_json::json!({ "release_id": &release.id }),
        );
        if let Err(error) = verify_live_test_artifact(&release.boot_writers).await {
            state.diagnostics.record(
                "test_release_execution_probe_failed",
                serde_json::json!({
                    "release_id": &release.id,
                    "error": format!("{error:#}"),
                }),
            );
            return Err(NO_TEST_PACKAGE_MESSAGE.into());
        }
        state.diagnostics.record(
            "test_release_execution_probe_passed",
            serde_json::json!({ "release_id": &release.id }),
        );
    }
    let (backup_dir, cache_dir) = if plan.kind == core::PlanKind::Install {
        let backup_dir = session
            .backup_dir
            .clone()
            .ok_or("Choose a folder for the stock backup before continuing.")?;
        let downloads_dir = session
            .downloads_dir
            .as_ref()
            .ok_or("Choose a folder for the stock backup before continuing.")?;
        (backup_dir, downloads_dir.clone())
    } else {
        (
            state.state_dir.join("unused-backups"),
            state.cache_dir.clone(),
        )
    };
    let tablet = session.device.as_mut().ok_or(NOT_CONNECTED_MESSAGE)?;

    let executor = Executor {
        cache_dir,
        backup_dir,
        state_dir: state.state_dir.clone(),
        diagnostics: Some(state.diagnostics.clone()),
        cancellation: Some(state.cancellation.clone()),
    };
    let sink = TauriSink {
        usage: UsageOperation::new(UsageClient::configured(), plan_release_id.as_deref()),
        app,
        progress: state.progress.clone(),
        diagnostics: state.diagnostics.clone(),
        run_id,
        sequence: AtomicU64::new(0),
    };
    // The executor also owns a guard for CLI callers. This outer GUI lease
    // bridges its return through status refresh and completion delivery.
    let _host_awake = rm_android_installer_runtime::HostSleepGuard::acquire(
        Some(&state.diagnostics),
        "gui_plan_completion",
    )
    .await
    .map_err(|error| operation_user_message(&error))?;
    if let Err(error) = executor
        .run(
            &sink,
            tablet,
            &plan,
            &facts,
            &confirmation,
            if write_risk_acknowledged {
                core::WRITE_RISK_ACKNOWLEDGEMENT
            } else {
                ""
            },
        )
        .await
    {
        state.diagnostics.record_error("gui_plan_failed", &error);
        return Err(operation_user_message(&error));
    }

    state
        .diagnostics
        .record("post_operation_inventory_started", serde_json::json!({}));
    let final_inventory =
        rm_android_installer_runtime::post_operation::refresh(tablet, Some(&state.diagnostics))
            .await
            .and_then(|fresh| {
                if !same_physical_tablet(&facts, &fresh) {
                    anyhow::bail!("final status belongs to a different physical tablet");
                }
                if let Some(slot) = completion::verified_android_slot(&plan) {
                    if fresh.running_slot != slot || !fresh.android_running {
                        anyhow::bail!("tablet state changed after Android's verified boot");
                    }
                }
                Ok(fresh)
            });
    let final_facts = match final_inventory {
        Ok(facts) => {
            state
                .diagnostics
                .record("post_operation_inventory_completed", serde_json::json!({}));
            Some(facts)
        }
        Err(error) => {
            state.diagnostics.record(
                "post_operation_inventory_failed",
                serde_json::json!({ "error": format!("{error:#}") }),
            );
            // All mandatory steps (including boot health and key cleanup)
            // already passed. Never reinterpret an optional refresh as a
            // failed flash, nor retain pre-operation facts as current state.
            session.device = None;
            None
        }
    };
    session.facts = final_facts.clone();
    let completed = completion::CompletedOperation::from_completed_plan(&plan, final_facts);
    state.diagnostics.record(
        "gui_plan_completed",
        serde_json::json!({
            "plan_kind": plan.kind, "status_refresh_warning": completed.warning.is_some(),
        }),
    );
    Ok(completed)
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .setup(|app| {
            let base = app
                .path()
                .app_data_dir()
                .context("cannot locate private application data storage")?;
            let diagnostics = DiagnosticLog::create(&base.join("logs"), "rm-android-installer")?;
            diagnostics.record(
                "gui_started",
                serde_json::json!({
                    "app_version": env!("CARGO_PKG_VERSION"),
                    "build_id": build_identity_value(),
                    "distribution_mode": distribution_mode().as_str(),
                }),
            );
            let cancellation = CancellationFlag::default();
            let operation_running = Arc::new(AtomicBool::new(false));
            let progress = Arc::new(StdMutex::new(None));
            let close_cancellation = cancellation.clone();
            let close_diagnostics = diagnostics.clone();
            let close_operation_running = operation_running.clone();
            let close_prompt_open = Arc::new(AtomicBool::new(false));
            let close_approved = Arc::new(AtomicBool::new(false));
            let window = app
                .get_webview_window("main")
                .context("cannot find the main installer window")?;
            let close_window = window.clone();
            let close_dialog = app.handle().clone();
            window.on_window_event(move |event| {
                match event {
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        if !close_operation_running.load(Ordering::Acquire) {
                            return;
                        }
                        if close_approved.swap(false, Ordering::AcqRel) {
                            close_cancellation.cancel();
                            close_diagnostics.record(
                                "active_operation_close_confirmed",
                                serde_json::json!({ "cancellation_signalled": true }),
                            );
                            return;
                        }

                        api.prevent_close();
                        if close_prompt_open.swap(true, Ordering::AcqRel) {
                            return;
                        }
                        close_diagnostics.record(
                            "active_operation_close_prompted",
                            serde_json::json!({}),
                        );
                        let prompt_open = close_prompt_open.clone();
                        let approved = close_approved.clone();
                        let operation = close_operation_running.clone();
                        let cancellation = close_cancellation.clone();
                        let diagnostics = close_diagnostics.clone();
                        let window = close_window.clone();
                        close_dialog
                            .dialog()
                            .message(
                                "Installation or recovery is still running. Closing now cancels the process and can leave the tablet's inactive system slot unfinished. You may need to reopen the installer and use Recovery.\n\nClose and cancel anyway?",
                            )
                            .title("Cancel the active operation?")
                            .kind(MessageDialogKind::Warning)
                            .buttons(MessageDialogButtons::OkCancelCustom(
                                "Close and cancel".into(),
                                "Keep running".into(),
                            ))
                            .show(move |should_close| {
                                prompt_open.store(false, Ordering::Release);
                                if should_close {
                                    approved.store(true, Ordering::Release);
                                    cancellation.cancel();
                                    diagnostics.record(
                                        "active_operation_close_accepted",
                                        serde_json::json!({ "cancellation_signalled": true }),
                                    );
                                    let _ = window.close();
                                } else {
                                    diagnostics.record(
                                        "active_operation_close_declined",
                                        serde_json::json!({ "operation_still_running": operation.load(Ordering::Acquire) }),
                                    );
                                }
                            });
                    }
                    tauri::WindowEvent::Destroyed
                        if close_operation_running.load(Ordering::Acquire) =>
                    {
                        close_cancellation.cancel();
                        close_diagnostics.record(
                            "active_operation_window_destroyed",
                            serde_json::json!({ "cancellation_signalled": true }),
                        );
                    }
                    _ => {}
                }
            });
            app.manage(AppState {
                session: Arc::new(Mutex::new(Session::default())),
                cache_dir: base.join("downloads"),
                state_dir: base.join("state"),
                diagnostics,
                cancellation,
                progress,
                operation_running,
                host_trust: HostKeyTrustStore::new(&base.join("state")),
                recovery_reviews: recovery_review::Reviews::default(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connect,
            forget_tablet_host_key,
            refresh_facts,
            load_releases,
            open_corresponding_source,
            open_project_link,
            pick_backup_dir,
            pick_restore_set,
            pending_recovery,
            open_active_log,
            installer_build_identity,
            host_power_environment,
            export_diagnostic_log,
            current_progress,
            recovery_review_status,
            report_progress_listener_failure,
            preflight,
            build_install_plan,
            build_boot_plan,
            build_update_plan,
            build_recovery_plan,
            restart_stock_for_recovery,
            run_plan,
        ])
        .run(tauri::generate_context!())
        .expect("failed to start the installer window");
}

#[cfg(test)]
mod tests {
    use super::corresponding_source_url;
    use super::{
        catalog_user_message, connection_user_message, operation_user_message,
        pending_recovery_matches_current_stock, same_physical_tablet, NO_TEST_PACKAGE_MESSAGE,
    };
    use rm_android_installer_core::{
        DeviceFacts, DistributionMode, ManifestError, ReleaseIndex, Slot,
    };
    use rm_android_installer_runtime::{PendingRecovery, TransactionStatus};

    #[test]
    fn operation_progress_serializes_identity_and_sequence_with_step_fields() {
        let progress = super::OperationProgress {
            run_id: "00000000-0000-0000-0000-000000000001".into(),
            sequence: 2,
            step: super::StepProgress {
                index: 0,
                total: 5,
                title: "Cleanup".into(),
                state: "running",
                detail: String::new(),
                fraction: None,
                overall_fraction: 0.0,
                completed_steps: 0,
                bytes_per_second: None,
            },
        };
        let value = serde_json::to_value(progress).unwrap();
        assert_eq!(value["runId"], "00000000-0000-0000-0000-000000000001");
        assert_eq!(value["sequence"], 2);
        assert_eq!(value["overallFraction"], 0.0);
        assert_eq!(value["total"], 5);
        assert!(value.get("step").is_none());
    }

    fn recovery_facts() -> DeviceFacts {
        serde_json::from_value(serde_json::json!({
            "model": "reMarkable Ferrari", "compatible": "fsl,imx8mm",
            "os_version": "3.27.3.0", "kernel_release": "kernel",
            "quill_library_sha256": "1".repeat(64), "root_source": "/dev/mmcblk0p3",
            "root_read_only": true, "mmc_device": "/dev/mmcblk0",
            "serial_hash": "2".repeat(64), "running_slot": "b", "selected_slot": "b",
            "root_a_errors": 0, "root_b_errors": 0, "swu_status": 0, "swu_applied": 0,
            "boot_flow": "regular", "secure_boot_unlocked": true, "battery_percent": 90,
            "battery_charging": true, "home_free_bytes": 20000000000u64,
            "root_a_bytes": 4294967296u64, "root_b_bytes": 4294967296u64,
            "root_a_mounted": false, "root_b_mounted": true,
            "updater_runtime_masked": true, "android_running": false,
            "inactive_android_present": false, "inactive_android_os_version": "",
            "inactive_android_quill_sha256": "", "inactive_android_runtime_channel": "",
            "inactive_android_release_id": "", "inactive_android_stock_slot": null,
            "inactive_android_slot": null, "auto_update_enabled": false,
            "xovi_autostart_present": false, "xovi_kill_switch": true,
            "runtime_commands": [], "lpgpr_dir": "/sys/devices/platform/lpgpr"
        }))
        .unwrap()
    }

    #[test]
    fn recovery_refresh_accepts_installer_owned_changes_but_not_another_tablet() {
        let before = recovery_facts();
        let mut after_failed_install = before.clone();
        after_failed_install.inactive_android_present = true;
        after_failed_install.inactive_android_os_version = "3.27.3.0".into();
        after_failed_install.inactive_android_runtime_channel = "android13".into();
        after_failed_install.inactive_android_release_id =
            "android13-rqmi-public-test-2026-08".into();
        after_failed_install.inactive_android_stock_slot = Some(Slot::B);
        after_failed_install.inactive_android_slot = Some(Slot::A);
        after_failed_install.reusable_android_data_channel = "android13".into();
        after_failed_install.reusable_android_data_bytes = 8_589_934_592;
        assert!(same_physical_tablet(&before, &after_failed_install));

        let mut another_tablet = after_failed_install;
        another_tablet.serial_hash = "3".repeat(64);
        assert!(!same_physical_tablet(&before, &another_tablet));
    }

    #[test]
    fn pending_recovery_remains_bound_to_its_original_stock_slot_and_os() {
        let facts = recovery_facts();
        let pending = PendingRecovery {
            session_id: "failed-install".into(),
            device_id: facts.serial_hash.chars().take(12).collect(),
            base_os: facts.os_version.clone(),
            target_slot: Slot::A,
            primary_backup_set: None,
            current_title: Some("Build Android on slot a".into()),
            status: TransactionStatus::Failed,
            updated_unix_ms: 1,
        };
        assert!(pending_recovery_matches_current_stock(&facts, &pending));

        let mut wrong_slot = pending.clone();
        wrong_slot.target_slot = Slot::B;
        assert!(!pending_recovery_matches_current_stock(&facts, &wrong_slot));

        let mut wrong_os = pending;
        wrong_os.base_os = "3.28.0.0".into();
        assert!(!pending_recovery_matches_current_stock(&facts, &wrong_os));
    }

    #[test]
    fn source_offer_is_resolved_only_from_a_known_published_release() {
        let index = ReleaseIndex::parse(include_str!("../../manifest/releases.example.json"))
            .expect("checked-in release example must parse");
        let release = &index.releases[0];
        assert_eq!(
            corresponding_source_url(&index, &release.id).unwrap(),
            release.corresponding_source.as_ref().unwrap().url
        );
        assert!(corresponding_source_url(&index, "not-a-release").is_err());
    }

    #[test]
    fn catalog_failures_are_short_user_messages_not_policy_details() {
        let test_error = ManifestError::Distribution(
            "no test release has all installation artifacts in a -test directory".into(),
        );
        assert_eq!(
            catalog_user_message(&test_error, DistributionMode::Test),
            NO_TEST_PACKAGE_MESSAGE
        );

        let cases = [
            (
                ManifestError::Distribution("internal production layout rule".into()),
                DistributionMode::Production,
            ),
            (
                ManifestError::Malformed("artifact has an unsafe basename".into()),
                DistributionMode::Production,
            ),
            (
                ManifestError::Authentication("Ed25519 signature mismatch".into()),
                DistributionMode::Production,
            ),
            (
                ManifestError::UnsupportedSchema(99),
                DistributionMode::Production,
            ),
        ];
        for (error, mode) in cases {
            let message = catalog_user_message(&error, mode);
            assert!(!message.contains("policy"));
            assert!(!message.contains("artifact"));
            assert!(!message.contains("Ed25519"));
            assert!(!message.contains("schema"));
            assert!(!message.contains("catalog"));
        }
    }

    #[test]
    fn transport_and_execution_details_stay_out_of_user_messages() {
        let connection =
            anyhow::anyhow!("the tablet refused the SSH conversation: authentication rejected");
        let connection_message = connection_user_message(&connection);
        assert!(connection_message.contains("SSH password"));
        assert!(connection_message.contains("Switch to reMarkable"));
        assert!(connection_message.contains("untouched other slot"));
        assert!(!connection_message.contains("conversation"));
        assert!(!connection_message.contains("rejected"));

        let execution = anyhow::anyhow!("step 'Re-check the tablet' failed: Channel send error");
        let execution_message = operation_user_message(&execution);
        assert!(execution_message.contains("connection to the tablet was interrupted"));
        assert!(!execution_message.contains("Channel"));
        assert!(!execution_message.contains("step"));
    }

    #[test]
    fn host_sleep_failure_is_actionable_and_does_not_blame_the_tablet() {
        let error = anyhow::anyhow!("host-specific D-Bus policy detail")
            .context(rm_android_installer_runtime::host_sleep::HOST_SLEEP_ERROR);
        let message = operation_user_message(&error);
        assert!(message.contains("computer-sleep protection"));
        assert!(message.contains("operation was not started"));
        assert!(!message.contains("host-specific"));
        assert!(!message.contains("connection to the tablet was interrupted"));
    }
}
