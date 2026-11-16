// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Runs a plan the core crate produced, one step at a time, emitting progress.
//!
//! The executor has no opinions: it may only perform the [`RemoteOp`] that the
//! core crate maps each step to. If a step is not in the plan, it does not
//! happen.

use anyhow::{anyhow, bail, Context, Result};
use rm_android_installer_core as core;
use rm_android_installer_core::remote::{remote_op, RemoteOp, REBOOT_QUEUED_MARKER};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

use crate::device::DeviceTransport;
use crate::diagnostics::DiagnosticLog;
use crate::digest::{sha256_file, sha256_file_with_progress};
use crate::journal::JournalStore;
use crate::progress::{CancellationFlag, ProgressSink, StepProgress};
use crate::storage::validate_install_storage;
use sha2::{Digest, Sha256};

pub struct Executor {
    pub cache_dir: PathBuf,
    pub backup_dir: PathBuf,
    /// Durable transaction journals. This must survive process and host
    /// restarts so an interrupted composition cannot be mistaken for stock.
    pub state_dir: PathBuf,
    /// Best-effort, privacy-bounded JSONL diagnostics. Logging can never make a
    /// device operation succeed or fail.
    pub diagnostics: Option<DiagnosticLog>,
    /// Desktop shells set this when their last window closes. Network
    /// downloads observe it for prompt cancellation; every step boundary also
    /// checks it so a surviving async runtime cannot silently continue a plan.
    pub cancellation: Option<CancellationFlag>,
}

struct Reporter<'a> {
    sink: &'a dyn ProgressSink,
    index: usize,
    total: usize,
    title: String,
    completed_work: u64,
    step_work: u64,
    total_work: u64,
    progress_floor: std::sync::Mutex<f64>,
    latest: std::sync::Mutex<Option<(StepProgress, tokio::time::Instant)>>,
}

const MIN_STEP_WORK: u64 = 64 * 1024 * 1024;
const DOWNLOAD_RETRY_INITIAL: Duration = Duration::from_secs(1);
const DOWNLOAD_RETRY_MAXIMUM: Duration = Duration::from_secs(15);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(30);
const RATE_SAMPLE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy)]
struct DownloadRetryPolicy {
    initial: Duration,
    maximum: Duration,
}

struct DownloadRetry<'a> {
    partial: &'a std::path::Path,
    written: u64,
    size_bytes: u64,
    attempt: u32,
    reason: &'static str,
}

#[derive(Clone, Copy)]
struct DownloadTransport {
    retry: DownloadRetryPolicy,
}

impl Default for DownloadRetryPolicy {
    fn default() -> Self {
        Self {
            initial: DOWNLOAD_RETRY_INITIAL,
            maximum: DOWNLOAD_RETRY_MAXIMUM,
        }
    }
}

impl DownloadRetryPolicy {
    fn delay(self, attempt: u32) -> Duration {
        let exponent = attempt.saturating_sub(1).min(20);
        let multiplier = 1_u32 << exponent;
        self.initial
            .checked_mul(multiplier)
            .unwrap_or(self.maximum)
            .min(self.maximum)
    }
}

fn transient_download_status(status: reqwest::StatusCode) -> bool {
    status.is_server_error()
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
}

fn transient_download_error(error: &reqwest::Error) -> bool {
    error.is_connect()
        || error.is_timeout()
        || error.is_body()
        // With identity encoding, reqwest reports a connection that closes
        // before Content-Length as a decode error even though no content
        // decoder is active. The signed size and final SHA-256 remain the
        // authority after the range retry.
        || error.is_decode()
        || error.is_request()
}

fn content_range_length(
    headers: &reqwest::header::HeaderMap,
    expected_start: u64,
    expected_total: u64,
) -> Result<u64> {
    let value = headers
        .get(reqwest::header::CONTENT_RANGE)
        .ok_or_else(|| anyhow!("the download server omitted Content-Range while resuming"))?
        .to_str()
        .context("the download server returned an invalid Content-Range header")?;
    let range = value
        .strip_prefix("bytes ")
        .ok_or_else(|| anyhow!("the download server returned a non-byte Content-Range"))?;
    let (bounds, total) = range
        .split_once('/')
        .ok_or_else(|| anyhow!("the download server returned a malformed Content-Range"))?;
    let (start, end) = bounds
        .split_once('-')
        .ok_or_else(|| anyhow!("the download server returned malformed range bounds"))?;
    let start = start
        .parse::<u64>()
        .context("the resumed download has an invalid start offset")?;
    let end = end
        .parse::<u64>()
        .context("the resumed download has an invalid end offset")?;
    let total = total
        .parse::<u64>()
        .context("the resumed download has an invalid total size")?;
    if start != expected_start || total != expected_total || end < start || end >= total {
        bail!(
            "the download server returned an unsafe resume range ({start}-{end}/{total}, expected start {expected_start} and total {expected_total})"
        );
    }
    Ok(end - start + 1)
}

fn download_validator(
    headers: &reqwest::header::HeaderMap,
) -> Option<reqwest::header::HeaderValue> {
    headers
        .get(reqwest::header::ETAG)
        .filter(|value| !value.as_bytes().starts_with(b"W/"))
        .cloned()
        .or_else(|| headers.get(reqwest::header::LAST_MODIFIED).cloned())
}

/// Short-window receive-rate meter. Waiting for a retry never counts as
/// transfer time: each new response starts a fresh sample window, then the
/// samples are smoothed enough that the GUI remains readable.
#[derive(Debug)]
struct DownloadRate {
    sample_started: Instant,
    sample_bytes: u64,
    smoothed_bytes_per_second: Option<f64>,
}

impl DownloadRate {
    fn new(now: Instant) -> Self {
        Self {
            sample_started: now,
            sample_bytes: 0,
            smoothed_bytes_per_second: None,
        }
    }

    fn restart_sample(&mut self, now: Instant) {
        self.sample_started = now;
        self.sample_bytes = 0;
    }

    fn observe(&mut self, now: Instant, bytes: u64) -> Option<u64> {
        self.sample_bytes = self.sample_bytes.saturating_add(bytes);
        let elapsed = now.saturating_duration_since(self.sample_started);
        if elapsed < RATE_SAMPLE_INTERVAL {
            return self
                .smoothed_bytes_per_second
                .map(|rate| rate.round() as u64);
        }
        let measured = self.sample_bytes as f64 / elapsed.as_secs_f64();
        let smoothed = match self.smoothed_bytes_per_second {
            Some(previous) => previous * 0.65 + measured * 0.35,
            None => measured,
        };
        self.smoothed_bytes_per_second = Some(smoothed);
        self.restart_sample(now);
        Some(smoothed.round() as u64)
    }
}

fn artifact_work(artifact_sizes: &HashMap<String, u64>, artifact: &str, passes: u64) -> u64 {
    artifact_sizes
        .get(artifact)
        .copied()
        .unwrap_or(MIN_STEP_WORK)
        .saturating_mul(passes)
        .max(MIN_STEP_WORK)
}

/// A deterministic work model for the progress display. It measures known
/// byte passes, not elapsed time: a 4 GiB stock backup therefore counts far
/// more than a quick safety probe. Operations without a meaningful byte count
/// receive a small floor so they remain visible and completion is monotonic.
fn plan_step_work(plan: &core::Plan) -> Vec<u64> {
    let artifact_sizes: HashMap<String, u64> = plan
        .steps
        .iter()
        .filter_map(|step| match step {
            core::Step::Download {
                artifact,
                size_bytes,
                ..
            } => Some((artifact.clone(), *size_bytes)),
            _ => None,
        })
        .collect();

    plan.steps
        .iter()
        .map(|step| match step {
            // Network transfer plus the mandatory local digest pass.
            core::Step::Download { size_bytes, .. } => {
                size_bytes.saturating_mul(2).max(MIN_STEP_WORK)
            }
            // The selected backup is one full device read.
            core::Step::BackupSlot { size_bytes, .. } => (*size_bytes).max(MIN_STEP_WORK),
            // Recovery validates the selected inactive-root image in full.
            core::Step::VerifyRestoreBackup { size_bytes, .. } => (*size_bytes).max(MIN_STEP_WORK),
            // A tablet-side clone reads and writes the complete root, while
            // verification hashes both source and target.
            core::Step::CloneStockRoot { size_bytes, .. }
            | core::Step::VerifyClonedRoot { size_bytes, .. } => {
                size_bytes.saturating_mul(2).max(MIN_STEP_WORK)
            }
            // Re-hash the selected backup, then stream it to the inactive root.
            core::Step::RestoreInactiveRoot { size_bytes, .. } => {
                size_bytes.saturating_mul(2).max(MIN_STEP_WORK)
            }
            core::Step::VerifyRestoredRoot { size_bytes, .. } => (*size_bytes).max(MIN_STEP_WORK),
            core::Step::InstallRuntimeAsset { artifact, .. }
            | core::Step::StageSlotTool { artifact, .. } => {
                artifact_work(&artifact_sizes, artifact, 2)
            }
            core::Step::ComposeAndroidRoot {
                payload_artifact, ..
            } => artifact_work(&artifact_sizes, payload_artifact, 3),
            core::Step::VerifyComposedRoot {
                payload_artifact, ..
            } => artifact_work(&artifact_sizes, payload_artifact, 2),
            // The userdata image is sparse; account for filesystem creation
            // without pretending every logical zero is physically written.
            core::Step::CreateAndroidStorage { size_bytes, .. } => {
                (size_bytes / 32).max(MIN_STEP_WORK)
            }
            _ => MIN_STEP_WORK,
        })
        .collect()
}

#[derive(Clone)]
struct VerifiedArtifact {
    path: PathBuf,
    /// Digest bound when the artifact passed its trust check. Keeping this
    /// beside the path prevents a changed backup and changed sidecar from
    /// redefining what a later restore is allowed to write.
    sha256: String,
}

impl Reporter<'_> {
    fn overall_fraction(&self, step_fraction: f64) -> f64 {
        if self.total_work == 0 {
            return 0.0;
        }
        let fraction = step_fraction.clamp(0.0, 1.0);
        (self.completed_work as f64 + self.step_work as f64 * fraction) / self.total_work as f64
    }

    fn running(&self, detail: String, fraction: Option<f64>) {
        self.running_with_rate(detail, fraction, None);
    }

    fn running_with_rate(
        &self,
        detail: String,
        fraction: Option<f64>,
        bytes_per_second: Option<u64>,
    ) {
        let mut floor = self
            .progress_floor
            .lock()
            .expect("progress reporter lock poisoned");
        if let Some(candidate) = fraction {
            *floor = (*floor).max(candidate.clamp(0.0, 1.0));
        }
        let effective_fraction = fraction.map(|_| *floor);
        let overall_fraction = self.overall_fraction(*floor);
        drop(floor);
        let progress = StepProgress {
            index: self.index,
            total: self.total,
            title: self.title.clone(),
            state: "running",
            detail,
            fraction: effective_fraction,
            overall_fraction,
            completed_steps: self.index,
            bytes_per_second,
        };
        *self.latest.lock().expect("progress activity lock poisoned") =
            Some((progress.clone(), tokio::time::Instant::now()));
        self.sink.on_step(progress);
    }

    /// Keep pending work observable without estimating a completion fraction.
    /// The timer is scoped to this future: it cannot outlive the step, report
    /// late completion, or retry/cancel a state-changing tablet command.
    async fn with_activity<T>(
        &self,
        work: impl std::future::Future<Output = T>,
        interval: Duration,
    ) -> T {
        tokio::pin!(work);
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        loop {
            tokio::select! {
                biased;
                result = &mut work => return result,
                _ = timer.tick() => {
                    let latest = self.latest.lock().expect("progress activity lock poisoned").clone();
                    if let Some((mut progress, changed)) = latest {
                        let waiting = changed.elapsed().as_secs();
                        if changed.elapsed() >= interval {
                            progress.detail = format!("{} · waiting {waiting}s", progress.detail);
                            if progress.bytes_per_second.is_some_and(|rate| rate > 0) {
                                progress.bytes_per_second = None;
                            }
                            self.sink.on_step(progress);
                        }
                    }
                }
            }
        }
    }

    fn done(&self, detail: String) {
        *self
            .progress_floor
            .lock()
            .expect("progress reporter lock poisoned") = 1.0;
        self.sink.on_step(StepProgress {
            index: self.index,
            total: self.total,
            title: self.title.clone(),
            state: "done",
            detail,
            fraction: Some(1.0),
            overall_fraction: self.overall_fraction(1.0),
            completed_steps: self.index + 1,
            bytes_per_second: None,
        });
    }
}

/// What the tablet reported about the Android userdata image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AndroidStorage {
    Absent,
    Kept,
    Repaired,
    Removed,
    Created,
}

/// Translate the storage script's result. Every refusal names its own reason:
/// the shells choose their wording from these messages, and a damaged image
/// must never be confused with a check that merely could not run.
fn android_storage_outcome(status: u32, stdout: &str) -> Result<AndroidStorage> {
    let reported = |marker: &str| stdout.lines().any(|line| line == marker);
    if status == 0 {
        for (marker, outcome) in [
            ("RMINSTALLER_STORAGE_ABSENT", AndroidStorage::Absent),
            ("RMINSTALLER_STORAGE_KEPT", AndroidStorage::Kept),
            ("RMINSTALLER_STORAGE_REPAIRED", AndroidStorage::Repaired),
            ("RMINSTALLER_STORAGE_REMOVED", AndroidStorage::Removed),
            ("RMINSTALLER_STORAGE_CREATED", AndroidStorage::Created),
        ] {
            if reported(marker) {
                return Ok(outcome);
            }
        }
    }
    match status {
        80 => bail!("a tool needed to prepare Android storage is missing on the tablet"),
        81 => bail!(
            "the existing Android app data on the tablet is not a storage file this release can reuse"
        ),
        82 => bail!(
            "the existing Android app data on the tablet is damaged and could not be repaired automatically"
        ),
        83 | 84 => bail!("could not create the Android storage filesystem on the tablet"),
        85 => bail!("the Android app data on the tablet is in use by a running Android system"),
        86 => bail!(
            "the existing Android app data on the tablet could not be checked; it was left unchanged"
        ),
        _ => bail!("the tablet could not prepare Android storage (status {status})"),
    }
}

fn validate_rebind(
    expected: &core::DeviceFacts,
    fresh: &core::DeviceFacts,
    requirements: &core::RebindRequirements,
) -> Result<()> {
    let mut changed = Vec::new();
    macro_rules! unchanged {
        ($field:ident) => {
            if expected.$field != fresh.$field {
                changed.push(stringify!($field));
            }
        };
    }
    unchanged!(model);
    unchanged!(compatible);
    unchanged!(os_version);
    unchanged!(kernel_release);
    unchanged!(quill_library_sha256);
    unchanged!(root_source);
    unchanged!(root_read_only);
    unchanged!(mmc_device);
    unchanged!(serial_hash);
    unchanged!(running_slot);
    unchanged!(selected_slot);
    unchanged!(root_a_bytes);
    unchanged!(root_b_bytes);
    unchanged!(root_a_mounted);
    unchanged!(root_b_mounted);
    unchanged!(secure_boot_unlocked);
    unchanged!(android_running);
    unchanged!(inactive_android_present);
    unchanged!(inactive_android_os_version);
    unchanged!(inactive_android_quill_sha256);
    unchanged!(inactive_android_runtime_channel);
    unchanged!(inactive_android_release_id);
    unchanged!(inactive_android_stock_slot);
    unchanged!(inactive_android_slot);
    unchanged!(inactive_android_device_family);
    unchanged!(lpgpr_dir);
    // Before storage preparation, a plan that discounted the existing
    // userdata allocation must stop if that allocation disappears or changes
    // shape. After preparation the step has either verified or created it, so
    // the expected preflight value is no longer the relevant state.
    if !requirements.prepared_stock {
        unchanged!(reusable_android_data_channel);
        unchanged!(reusable_android_data_bytes);
    }
    if !changed.is_empty() {
        bail!(
            "device identity or safety-critical state changed unexpectedly for this installation stage: {}",
            changed.join(", ")
        );
    }

    if fresh.device_family().is_none()
        || fresh.android_running
        || !fresh.secure_boot_unlocked
        || !fresh.root_read_only
    {
        bail!("the tablet is no longer a clean, unlocked supported reMarkable stock boot");
    }
    if fresh.selected_slot != fresh.running_slot {
        bail!("the eMMC selector no longer matches the running stock slot");
    }
    let expected_root = fresh.running_slot.root_partition(&fresh.mmc_device);
    if fresh.root_source != expected_root || fresh.root_mounted(fresh.target_slot()) {
        bail!("live-root identity changed or the inactive root became mounted");
    }
    if fresh.root_a_bytes != fresh.root_b_bytes
        || !(core::preflight::MINIMUM_ROOT_BYTES..=core::preflight::MAXIMUM_ROOT_BYTES)
            .contains(&fresh.root_a_bytes)
    {
        bail!("the A/B root layout is not the verified equal reMarkable layout");
    }
    let running_errors = match fresh.running_slot {
        core::Slot::A => fresh.root_a_errors,
        core::Slot::B => fresh.root_b_errors,
    };
    if running_errors != 0 {
        bail!("the running stock slot no longer has a clean boot acknowledgement");
    }
    if fresh.boot_flow != "regular" {
        bail!("stock boot flow changed from regular");
    }
    if fresh.swu_applied != 0 || fresh.swu_status > 1 {
        bail!("stock OTA state is outside the audited idle/pending-reboot states");
    }
    if fresh.battery_percent < core::preflight::MINIMUM_BATTERY_PERCENT && !fresh.battery_charging {
        bail!("battery fell below the safe threshold and is not charging");
    }
    if fresh.home_free_bytes < requirements.required_home_bytes {
        bail!("encrypted home no longer has enough free space for this release");
    }
    if requirements.prepared_stock
        && (fresh.swu_status != 0
            || fresh.auto_update_enabled
            || (fresh.xovi_autostart_present && !fresh.xovi_kill_switch)
            || !fresh.updater_runtime_masked)
    {
        bail!("stock preparation did not leave OTA idle, automatic updates off, Xovi inhibited, and update services runtime-masked");
    }
    Ok(())
}

fn validate_clone_binding(
    facts: &core::DeviceFacts,
    source_slot: core::Slot,
    target_slot: core::Slot,
    source_partition: &str,
    target_partition: &str,
    transport_bytes: u64,
    step_bytes: u64,
) -> Result<()> {
    if source_slot != facts.running_slot || target_slot != facts.target_slot() {
        bail!("root clone is not bound from the running stock slot to the inactive slot");
    }
    let expected_source = source_slot.root_partition(&facts.mmc_device);
    let expected_target = target_slot.root_partition(&facts.mmc_device);
    if source_partition != expected_source || target_partition != expected_target {
        bail!("root clone partitions do not match the rebound tablet slot layout");
    }
    if source_partition == target_partition || target_partition == facts.root_source {
        bail!("refusing a root clone that could write the running stock root");
    }
    if transport_bytes != step_bytes
        || step_bytes != facts.root_bytes(source_slot)
        || step_bytes != facts.root_bytes(target_slot)
    {
        bail!("root clone length does not match both verified root partitions");
    }
    Ok(())
}

fn authorize_remote_op(
    op: &RemoteOp,
    plan_confirmation: &str,
    confirmation: &str,
    write_risk_acknowledgement: &str,
    title: &str,
) -> Result<()> {
    if !op.writes_device_state() {
        return Ok(());
    }
    if confirmation != plan_confirmation {
        bail!("refusing to run '{title}': the confirmation does not match this tablet and slot");
    }
    if write_risk_acknowledgement != core::WRITE_RISK_ACKNOWLEDGEMENT {
        bail!("refusing to run '{title}': responsibility for device writes was not explicitly acknowledged");
    }
    Ok(())
}

fn transport_summary(op: &RemoteOp) -> (&'static str, Option<u64>) {
    match op {
        RemoteOp::Exec { .. } => ("remote_command", None),
        RemoteOp::StreamToBlockDevice { expect_bytes, .. } => {
            ("write_block_device", Some(*expect_bytes))
        }
        RemoteOp::CloneBlockDevice { byte_count, .. } => ("clone_block_device", Some(*byte_count)),
        RemoteOp::CompareBlockDevices { byte_count, .. } => {
            ("compare_block_devices", Some(*byte_count))
        }
        RemoteOp::HashBlockDevice { byte_count, .. } => ("hash_block_device", Some(*byte_count)),
        RemoteOp::UploadFile { .. } => ("upload_file", None),
        RemoteOp::ReadBlockDevice { byte_count, .. } => ("read_block_device", Some(*byte_count)),
        RemoteOp::Local => ("local", None),
    }
}

async fn write_bound_inventory(
    directory: &std::path::Path,
    facts: &core::DeviceFacts,
) -> Result<()> {
    tokio::fs::create_dir_all(directory).await?;
    harden_directory(directory).await?;
    let path = directory.join("inventory.json");
    let mut bytes = serde_json::to_vec_pretty(facts)?;
    bytes.push(b'\n');
    if path.exists() {
        let saved: core::DeviceFacts = serde_json::from_slice(&tokio::fs::read(&path).await?)?;
        if saved.serial_hash != facts.serial_hash
            || saved.model != facts.model
            || saved.compatible != facts.compatible
            || saved.os_version != facts.os_version
            || saved.kernel_release != facts.kernel_release
            || saved.quill_library_sha256 != facts.quill_library_sha256
            || saved.mmc_device != facts.mmc_device
            || saved.root_source != facts.root_source
            || saved.running_slot != facts.running_slot
            || saved.root_a_bytes != facts.root_a_bytes
            || saved.root_b_bytes != facts.root_b_bytes
        {
            bail!(
                "{} contains a backup bound to different device facts",
                directory.display()
            );
        }
        return Ok(());
    }
    let partial = path.with_file_name("inventory.json.partial");
    if partial.exists() {
        tokio::fs::remove_file(&partial).await?;
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&partial).await?;
    harden_file(&partial).await?;
    file.write_all(&bytes).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&partial, &path).await?;
    sync_parent(&path)?;
    Ok(())
}

async fn write_sidecar(image: &std::path::Path, digest: &str) -> Result<()> {
    let filename = image
        .file_name()
        .ok_or_else(|| anyhow!("backup image has no basename"))?
        .to_string_lossy();
    let sidecar = image.with_file_name(format!("{filename}.sha256"));
    if sidecar.exists() {
        bail!(
            "refusing to overwrite existing checksum {}",
            sidecar.display()
        );
    }
    let partial = image.with_file_name(format!("{filename}.sha256.partial"));
    if partial.exists() {
        tokio::fs::remove_file(&partial).await?;
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&partial).await?;
    harden_file(&partial).await?;
    file.write_all(format!("{digest}  {filename}\n").as_bytes())
        .await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&partial, &sidecar).await?;
    sync_parent(&sidecar)?;
    Ok(())
}

fn sync_parent(_path: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    if let Some(parent) = _path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

async fn harden_directory(_path: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o700)).await?;
    }
    Ok(())
}

async fn harden_file(_path: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o600)).await?;
    }
    Ok(())
}

fn regular_file_size(path: &std::path::Path) -> Result<Option<u64>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("{} is not a non-redirected regular file", path.display());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("{} is a filesystem redirection", path.display());
        }
    }
    Ok(Some(metadata.len()))
}

fn open_download_partial(path: &std::path::Path, append: bool) -> Result<tokio::fs::File> {
    // Inspect before a truncating open so a pre-existing reparse point is
    // rejected without touching its target. Platform no-follow flags close the
    // replacement race for the final path component.
    let _ = regular_file_size(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .with_context(|| format!("cannot open partial download {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("partial download {} is not a regular file", path.display());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("partial download {} is a reparse point", path.display());
        }
    }
    Ok(tokio::fs::File::from_std(file))
}

fn backup_binding_matches(saved: &core::DeviceFacts, current: &core::DeviceFacts) -> bool {
    saved.model == current.model
        && saved.compatible == current.compatible
        && saved.os_version == current.os_version
        && saved.kernel_release == current.kernel_release
        && saved.quill_library_sha256 == current.quill_library_sha256
        && saved.mmc_device == current.mmc_device
        && saved.serial_hash == current.serial_hash
        && saved.root_source == current.root_source
        && saved.running_slot == current.running_slot
        && saved.root_a_bytes == current.root_a_bytes
        && saved.root_b_bytes == current.root_b_bytes
}

async fn read_backup_inventory(path: &std::path::Path) -> Result<core::DeviceFacts> {
    let bytes = tokio::fs::read(path.join("inventory.json"))
        .await
        .with_context(|| format!("cannot read backup inventory in {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("backup inventory in {} is malformed", path.display()))
}

async fn verify_backup_image(path: &std::path::Path, expected_size: u64) -> Result<String> {
    let metadata = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("backup image {} is missing", path.display()))?;
    if !metadata.is_file() || metadata.len() != expected_size {
        bail!(
            "backup image {} is not exactly {expected_size} bytes",
            path.display()
        );
    }
    let filename = path
        .file_name()
        .ok_or_else(|| anyhow!("backup image has no basename"))?
        .to_string_lossy();
    let sidecar = path.with_file_name(format!("{filename}.sha256"));
    let text = tokio::fs::read_to_string(&sidecar)
        .await
        .with_context(|| format!("checksum sidecar {} is missing", sidecar.display()))?;
    let fields: Vec<_> = text.split_whitespace().collect();
    if fields.len() != 2
        || fields[1] != filename
        || fields[0].len() != 64
        || !fields[0]
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        bail!("checksum sidecar {} is malformed", sidecar.display());
    }
    let actual = sha256_file(path).await?;
    if actual != fields[0] {
        bail!("backup image {} failed its checksum", path.display());
    }
    Ok(actual)
}

async fn verify_one_restore_backup(
    backup_set: &std::path::Path,
    current: &core::DeviceFacts,
    target: core::Slot,
    target_size: u64,
) -> Result<VerifiedArtifact> {
    let set = tokio::fs::canonicalize(backup_set)
        .await
        .with_context(|| format!("cannot resolve backup set {}", backup_set.display()))?;
    let inventory = read_backup_inventory(&set).await?;
    if !backup_binding_matches(&inventory, current) {
        bail!(
            "the selected backup does not belong to this exact tablet, running stock slot, and OS/kernel/Quill baseline"
        );
    }
    if current.root_bytes(target) != target_size {
        bail!("restore plan target size does not match the bound inventory");
    }
    let image = set.join(format!("root_{}.img", target.as_str()));
    let digest = verify_backup_image(&image, target_size).await?;
    Ok(VerifiedArtifact {
        path: image,
        sha256: digest,
    })
}

async fn verify_restore_backup(
    primary_set: &std::path::Path,
    current: &core::DeviceFacts,
    target: core::Slot,
    target_size: u64,
) -> Result<VerifiedArtifact> {
    if current.android_running
        || !current.root_read_only
        || current.selected_slot != current.running_slot
        || current.root_mounted(current.target_slot())
    {
        bail!("restore requires a clean stock boot with the inactive root unmounted");
    }

    verify_one_restore_backup(primary_set, current, target, target_size).await
}

// Reporting is advisory and accepts only fixed signals. This guard reports an
// observed error/cancellation, but cannot fabricate an outcome after a crash.
struct InstallUsageGuard<'a> {
    sink: &'a dyn ProgressSink,
    started: bool,
    completed: bool,
}

impl<'a> InstallUsageGuard<'a> {
    fn new(sink: &'a dyn ProgressSink, started: bool) -> Self {
        if started {
            sink.on_usage(crate::usage::UsageSignal::InstallationStarted);
        }
        Self {
            sink,
            started,
            completed: false,
        }
    }
    fn complete(&mut self) {
        self.completed = true;
        if self.started {
            self.sink
                .on_usage(crate::usage::UsageSignal::InstallationSucceeded);
        }
    }
}
impl Drop for InstallUsageGuard<'_> {
    fn drop(&mut self) {
        if self.started && !self.completed {
            self.sink
                .on_usage(crate::usage::UsageSignal::InstallationFailed);
        }
    }
}

impl Executor {
    /// Record how leftover Android userdata was settled. Only statuses are
    /// kept: the checker's own output can name files inside the image.
    fn record_android_storage(
        &self,
        replace: bool,
        stdout: &str,
        status: u32,
        outcome: &Result<AndroidStorage>,
    ) {
        let Some(log) = &self.diagnostics else {
            return;
        };
        let fsck = stdout
            .lines()
            .find_map(|line| line.strip_prefix("RMINSTALLER_STORAGE_FSCK "))
            .filter(|statuses| {
                statuses
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '=' | ' '))
            });
        log.record(
            "android_storage_settled",
            serde_json::json!({
                "requested": if replace { "replace" } else { "keep" },
                "remote_status": status,
                "outcome": match outcome {
                    Ok(AndroidStorage::Absent) => "absent",
                    Ok(AndroidStorage::Kept) => "kept",
                    Ok(AndroidStorage::Repaired) => "repaired",
                    Ok(AndroidStorage::Removed) => "removed",
                    Ok(AndroidStorage::Created) => "created",
                    Err(_) => "refused",
                },
                "filesystem_check": fsck,
            }),
        );
    }

    fn cancellation_requested(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(CancellationFlag::is_cancelled)
    }

    fn ensure_not_cancelled(&self) -> Result<()> {
        if self.cancellation_requested() {
            bail!("installation cancelled because the installer window was closed");
        }
        Ok(())
    }

    /// Both values are checked at the actual RemoteOp boundary, before the
    /// first operation capable of changing tablet state.
    pub async fn run<D: DeviceTransport + ?Sized>(
        &self,
        sink: &dyn ProgressSink,
        device: &mut D,
        plan: &core::Plan,
        facts: &core::DeviceFacts,
        confirmation: &str,
        write_risk_acknowledgement: &str,
    ) -> Result<()> {
        self.ensure_not_cancelled()?;
        let _host_awake =
            crate::HostSleepGuard::acquire(self.diagnostics.as_ref(), "plan_execution").await?;
        self.run_inhibited(
            sink,
            device,
            plan,
            facts,
            confirmation,
            write_risk_acknowledgement,
        )
        .await
    }

    /// The public runner acquires the host power request before entering this
    /// body. Unit tests call the body with a mock tablet, without inhibiting
    /// the developer's computer or depending on a desktop power service.
    async fn run_inhibited<D: DeviceTransport + ?Sized>(
        &self,
        sink: &dyn ProgressSink,
        device: &mut D,
        plan: &core::Plan,
        facts: &core::DeviceFacts,
        confirmation: &str,
        write_risk_acknowledgement: &str,
    ) -> Result<()> {
        self.ensure_not_cancelled()?;
        let journal_store = JournalStore::new(&self.state_dir)?;
        let _installer_lock = journal_store.acquire_lock()?;
        if let Some(log) = &self.diagnostics {
            log.record(
                "plan_requested",
                serde_json::json!({
                    "plan_kind": plan.kind,
                    "step_count": plan.steps.len(),
                    "device_id": facts.serial_hash.chars().take(12).collect::<String>(),
                    "model": facts.model,
                    "base_os": facts.os_version,
                    "kernel_release": facts.kernel_release,
                    "running_slot": facts.running_slot,
                    "target_slot": facts.target_slot(),
                    "battery_percent": facts.battery_percent,
                    "battery_charging": facts.battery_charging,
                    "home_free_bytes": facts.home_free_bytes,
                }),
            );
        }
        if plan.kind == core::PlanKind::Install {
            if let Some(log) = &self.diagnostics {
                log.record(
                    "host_storage_validation_started",
                    serde_json::json!({ "backup_folder_selected": true }),
                );
            }
        }
        if let Err(error) = validate_install_storage(plan, facts, &self.cache_dir, &self.backup_dir)
        {
            if let Some(log) = &self.diagnostics {
                log.record_error("host_storage_validation_failed", &error);
            }
            return Err(error);
        }
        if plan.kind == core::PlanKind::Install {
            if let Some(log) = &self.diagnostics {
                log.record("host_storage_validation_passed", serde_json::json!({}));
            }
        }
        let total = plan.steps.len();
        let step_work = plan_step_work(plan);
        let total_work = step_work
            .iter()
            .copied()
            .fold(0u64, u64::saturating_add)
            .max(1);
        let mut completed_work = 0u64;
        let mut artifacts: HashMap<String, VerifiedArtifact> = HashMap::new();
        let mut current_facts = facts.clone();
        let run_id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("the host clock is before the Unix epoch")?
            .as_nanos();
        let device_id: String = facts.serial_hash.chars().take(12).collect();
        if matches!(
            plan.kind,
            core::PlanKind::Install | core::PlanKind::BootAndroid
        ) {
            if let Some(pending) = journal_store.latest_pending(Some(&device_id))? {
                bail!(
                    "an earlier install reached the inactive-root write and did not complete (session {}, step {}). Restore that slot from its verified backup before installing or booting it",
                    pending.session_id,
                    pending.current_title.unwrap_or_else(|| "unknown".into()),
                );
            }
        }
        let log_session = self
            .diagnostics
            .as_ref()
            .map(DiagnosticLog::session_id)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| std::process::id().to_string());
        // A GUI process can run more than one plan while retaining one
        // diagnostic session. Journals must still be one-per-plan so a later
        // update/restore cannot overwrite earlier recovery evidence.
        let session_id = format!("{log_session}-{run_id}");
        let recovery_set = plan.steps.iter().find_map(|step| match step {
            core::Step::VerifyRestoreBackup { primary_set, .. } => Some(primary_set.clone()),
            _ => None,
        });
        let primary_backup_set = if plan.kind == core::PlanKind::Install {
            Some(self.backup_dir.clone())
        } else {
            recovery_set
        };
        let mut journal = journal_store.start(&session_id, plan, facts, primary_backup_set)?;
        let mut usage = InstallUsageGuard::new(
            sink,
            plan.kind == core::PlanKind::Install
                && confirmation == plan.confirmation
                && write_risk_acknowledgement == core::WRITE_RISK_ACKNOWLEDGEMENT,
        );

        for (index, step) in plan.steps.iter().enumerate() {
            self.ensure_not_cancelled()?;
            let reporter = Reporter {
                sink,
                index,
                total,
                title: step.title(),
                completed_work,
                step_work: step_work[index],
                total_work,
                progress_floor: std::sync::Mutex::new(0.0),
                latest: std::sync::Mutex::new(None),
            };
            let op = remote_op(step, current_facts.running_slot, &current_facts.lpgpr_dir);
            authorize_remote_op(
                &op,
                &plan.confirmation,
                confirmation,
                write_risk_acknowledgement,
                &reporter.title,
            )?;
            let root_mutation = matches!(
                step,
                core::Step::ComposeAndroidRoot { .. }
                    | core::Step::NormalizeInactiveFilesystem { .. }
                    | core::Step::CloneStockRoot { .. }
                    | core::Step::RestoreInactiveRoot { .. }
            );
            let (transport, declared_bytes) = transport_summary(&op);
            let declared_bytes = declared_bytes.or(match step {
                core::Step::Download { size_bytes, .. } => Some(*size_bytes),
                _ => None,
            });
            journal.begin_step(index, reporter.title.clone(), root_mutation);
            journal_store.save(&journal)?;
            if let Some(log) = &self.diagnostics {
                log.record(
                    "step_started",
                    serde_json::json!({
                        "index": index,
                        "total": total,
                        "title": reporter.title,
                        "destructive": step.is_destructive(),
                        "root_mutation": root_mutation,
                        "transport": transport,
                        "declared_bytes": declared_bytes,
                    }),
                );
            }
            reporter.running("Starting this task".into(), None);
            let step_started = std::time::Instant::now();
            let result = async {
                self.ensure_not_cancelled()?;
                let detail = reporter
                    .with_activity(
                        self.run_step(
                            &reporter,
                            device,
                            &mut current_facts,
                            step,
                            op,
                            &mut artifacts,
                        ),
                        Duration::from_secs(2),
                    )
                    .await?;
                self.ensure_not_cancelled()?;
                Ok::<String, anyhow::Error>(detail)
            }
            .await
            .with_context(|| format!("step '{}' failed", reporter.title));
            let detail = match result {
                Ok(detail) => detail,
                Err(error) => {
                    journal.fail();
                    let _ = journal_store.save(&journal);
                    if let Some(log) = &self.diagnostics {
                        log.record(
                            "step_failed",
                            serde_json::json!({
                                "index": index,
                                "title": reporter.title,
                                "duration_ms": step_started.elapsed().as_millis(),
                                "error_chain": error.chain().map(ToString::to_string).collect::<Vec<_>>(),
                            }),
                        );
                    }
                    return Err(error);
                }
            };
            use crate::usage::UsageSignal;
            match step {
                core::Step::Download { .. }
                    if !plan.steps[index + 1..]
                        .iter()
                        .any(|s| matches!(s, core::Step::Download { .. })) =>
                {
                    sink.on_usage(UsageSignal::DownloadsReady)
                }
                core::Step::VerifyComposedRoot { .. } => sink.on_usage(UsageSignal::BuildInstalled),
                core::Step::BootAndroid { .. } => sink.on_usage(UsageSignal::SlotSwitched),
                core::Step::ConfirmAndroidHealthy { .. } => {
                    sink.on_usage(UsageSignal::AndroidLaunched)
                }
                _ => {}
            }
            reporter.done(detail);
            completed_work = completed_work.saturating_add(step_work[index]);
            journal.finish_step(index + 1);
            journal_store.save(&journal)?;
            if let Some(log) = &self.diagnostics {
                log.record(
                    "step_completed",
                    serde_json::json!({
                        "index": index,
                        "title": reporter.title,
                        "duration_ms": step_started.elapsed().as_millis(),
                    }),
                );
            }
        }
        if matches!(
            plan.kind,
            core::PlanKind::Restore | core::PlanKind::Uninstall
        ) {
            device
                .clear_reboot_access()
                .await
                .context("could not remove one-time recovery access")?;
        }
        journal.complete();
        journal_store.save(&journal)?;
        if matches!(
            plan.kind,
            core::PlanKind::Restore | core::PlanKind::Uninstall
        ) {
            journal_store.resolve_pending(&device_id, &session_id)?;
        }
        if let Some(log) = &self.diagnostics {
            log.record(
                "plan_completed",
                serde_json::json!({ "plan_kind": plan.kind }),
            );
        }
        usage.complete();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // explicit execution context; grouping would obscure mutability
    async fn run_step<D: DeviceTransport + ?Sized>(
        &self,
        reporter: &Reporter<'_>,
        device: &mut D,
        facts: &mut core::DeviceFacts,
        step: &core::Step,
        op: RemoteOp,
        artifacts: &mut HashMap<String, VerifiedArtifact>,
    ) -> Result<String> {
        use core::Step;

        // Download verification happens locally before any device operation.
        if let Step::Download {
            artifact,
            url,
            sha256,
            size_bytes,
            local_path,
        } = step
        {
            let path = match local_path {
                // Already on this disk. Verify it where it lies: copying
                // four gigabytes into the cache only to read them straight
                // back out buys nothing.
                Some(source) => {
                    reporter.running("verifying the file on this computer".into(), Some(0.0));
                    let actual_size = tokio::fs::metadata(source).await?.len();
                    if actual_size != *size_bytes {
                        bail!(
                            "{} is {actual_size} bytes, expected exactly {size_bytes}",
                            source.display()
                        );
                    }
                    let seen = sha256_file_with_progress(source, |done, all| {
                        reporter.running(
                            format!("verifying: {} of {} MB", done / 1_000_000, all / 1_000_000),
                            Some(done as f64 / all.max(1) as f64),
                        );
                    })
                    .await
                    .with_context(|| format!("reading {}", source.display()))?;
                    if seen != *sha256 {
                        bail!(
                            "{} has changed since it was chosen. Pick the files again so the \
                                 digests match what will be written.",
                            source.display()
                        );
                    }
                    source.clone()
                }
                None => self
                    .download(reporter, url, sha256, *size_bytes)
                    .await
                    .with_context(|| format!("downloading the {artifact}"))?,
            };
            if artifact == "host payload" {
                reporter.running("checking payload ownership and permissions".into(), None);
                payload_file_digests(&path).await.context(
                        "the host payload has unsafe deployment metadata; no tablet writes have started",
                    )?;
            }
            artifacts.insert(
                artifact.clone(),
                VerifiedArtifact {
                    path,
                    sha256: sha256.clone(),
                },
            );
            return Ok("verified".into());
        }

        match (step, op) {
            (
                Step::Rebind {
                    expected,
                    requirements,
                },
                RemoteOp::Exec { command },
            ) => {
                // A release can take longer than russh's inactivity timeout to
                // download on the host. Rebind is deliberately read-only, so
                // replace the possibly idle SSH session before re-running the
                // inventory instead of teaching generic commands to retry (a
                // retry of a state-changing command would be unsafe).
                reporter.running(
                    "opening a fresh tablet connection for the safety re-check".into(),
                    None,
                );
                if let Some(log) = &self.diagnostics {
                    log.record(
                        "safety_recheck_reconnect_started",
                        serde_json::json!({ "reason": "fresh_session_boundary" }),
                    );
                }
                device
                    .reconnect()
                    .await
                    .context("opening a fresh SSH session for the safety re-check")?;
                reporter.running(
                    "Reading tablet identity, slots, battery and update state".into(),
                    None,
                );
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?
                    .ok()?
                    .to_string();
                let fresh = core::DeviceFacts::parse(&output)
                    .map_err(|error| anyhow!(error.to_string()))?;
                validate_rebind(expected, &fresh, requirements)?;
                *facts = fresh;
                Ok("same tablet; all safety gates still hold".into())
            }

            (
                Step::VerifyRestoreBackup {
                    slot,
                    primary_set,
                    expected,
                    size_bytes,
                },
                RemoteOp::Local,
            ) => {
                reporter.running("checking the bound inactive-root backup".into(), None);
                let verified =
                    verify_restore_backup(primary_set, expected, *slot, *size_bytes).await?;
                artifacts.insert(format!("stock root {}", slot.as_str()), verified);
                Ok("the selected backup matches this tablet".into())
            }

            (
                Step::BackupSlot {
                    partition,
                    size_bytes,
                    slot,
                },
                RemoteOp::ReadBlockDevice { .. },
            ) => {
                tokio::fs::create_dir_all(&self.backup_dir).await?;
                let primary_set = tokio::fs::canonicalize(&self.backup_dir).await?;
                write_bound_inventory(&primary_set, facts).await?;
                let filename = format!("root_{}.img", slot.as_str());
                let destination = primary_set.join(&filename);
                let mut report_progress = |done: u64, all: u64| {
                    reporter.running(
                        format!(
                            "reading stock from the tablet: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some(done as f64 / all.max(1) as f64),
                    );
                };
                let digest = device
                    .read_block_device(partition, *size_bytes, &destination, &mut report_progress)
                    .await?;
                write_sidecar(&destination, &digest).await?;

                // Publish only after the selected backup has been completely
                // read, hashed, and given its exact checksum sidecar.
                artifacts.insert(
                    format!("stock root {}", slot.as_str()),
                    VerifiedArtifact {
                        path: destination,
                        sha256: digest,
                    },
                );
                Ok(format!("backup verified in {}", primary_set.display()))
            }

            (
                Step::CloneStockRoot {
                    source_slot,
                    target_slot,
                    size_bytes,
                    ..
                },
                RemoteOp::CloneBlockDevice {
                    source_partition,
                    target_partition,
                    byte_count,
                },
            ) => {
                validate_clone_binding(
                    facts,
                    *source_slot,
                    *target_slot,
                    &source_partition,
                    &target_partition,
                    byte_count,
                    *size_bytes,
                )?;
                let mut report_progress = |done: u64, all: u64| {
                    reporter.running(
                        format!(
                            "cloning stock directly on the tablet: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some(done as f64 / all.max(1) as f64),
                    );
                };
                device
                    .clone_block_device(
                        &source_partition,
                        &target_partition,
                        byte_count,
                        &mut report_progress,
                    )
                    .await?;
                Ok("inactive root cloned; full comparison still required".into())
            }

            (
                Step::VerifyClonedRoot {
                    source_slot,
                    target_slot,
                    size_bytes,
                    ..
                },
                RemoteOp::CompareBlockDevices {
                    source_partition,
                    target_partition,
                    byte_count,
                },
            ) => {
                validate_clone_binding(
                    facts,
                    *source_slot,
                    *target_slot,
                    &source_partition,
                    &target_partition,
                    byte_count,
                    *size_bytes,
                )?;
                let mut source_progress = |done: u64, all: u64| {
                    reporter.running(
                        format!(
                            "hashing the running stock root: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some((done as f64 / all.max(1) as f64) * 0.5),
                    );
                };
                let source_digest = device
                    .hash_block_device(&source_partition, byte_count, &mut source_progress)
                    .await?;
                let mut target_progress = |done: u64, all: u64| {
                    reporter.running(
                        format!(
                            "hashing the cloned inactive root: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some(0.5 + (done as f64 / all.max(1) as f64) * 0.5),
                    );
                };
                let target_digest = device
                    .hash_block_device(&target_partition, byte_count, &mut target_progress)
                    .await?;
                if source_digest != target_digest {
                    bail!(
                        "inactive slot {} does not match running stock slot {}; do not boot it",
                        target_slot.as_str(),
                        source_slot.as_str()
                    );
                }
                Ok("both full roots have the same SHA-256 digest".into())
            }

            (
                Step::RestoreInactiveRoot {
                    backup_artifact,
                    size_bytes,
                    ..
                },
                RemoteOp::StreamToBlockDevice {
                    partition,
                    expect_bytes,
                },
            ) => {
                if expect_bytes != *size_bytes {
                    bail!("restore plan and transport disagree about the partition size");
                }
                let source = artifacts.get(backup_artifact).ok_or_else(|| {
                    anyhow!("the verified backup artifact '{backup_artifact}' is missing")
                })?;
                if tokio::fs::metadata(&source.path).await?.len() != *size_bytes {
                    bail!("the verified backup changed size before restore");
                }
                let source_digest = sha256_file_with_progress(&source.path, |done, all| {
                    reporter.running(
                        format!(
                            "re-checking the backup: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some((done as f64 / all.max(1) as f64) / 3.0),
                    );
                })
                .await?;
                if source_digest != source.sha256 {
                    bail!("the verified backup changed after it was checked");
                }
                reporter.running(
                    format!("writing only inactive {partition}"),
                    Some(1.0 / 3.0),
                );
                let mut report_progress = |done: u64, all: u64| {
                    reporter.running(
                        format!(
                            "writing inactive slot: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some(1.0 / 3.0 + (done as f64 / all.max(1) as f64) * 2.0 / 3.0),
                    );
                };
                let sent = device
                    .write_block_device(&partition, &source.path, &mut report_progress)
                    .await?;
                if sent != *size_bytes {
                    bail!("restore sent {sent} bytes, expected exactly {size_bytes}");
                }
                Ok("inactive stock root written; read-back still required".into())
            }

            (
                Step::VerifyRestoredRoot {
                    slot,
                    backup_artifact,
                    size_bytes,
                    ..
                },
                RemoteOp::HashBlockDevice {
                    partition,
                    byte_count,
                },
            ) => {
                if byte_count != *size_bytes {
                    bail!("restore plan and read-back disagree about the partition size");
                }
                let source = artifacts.get(backup_artifact).ok_or_else(|| {
                    anyhow!("the verified backup artifact '{backup_artifact}' is missing")
                })?;
                let mut hash_progress = |done: u64, all: u64| {
                    reporter.running(
                        format!(
                            "hashing restored {partition}: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some(done as f64 / all.max(1) as f64),
                    );
                };
                let actual = device
                    .hash_block_device(&partition, byte_count, &mut hash_progress)
                    .await?;
                if actual != source.sha256 {
                    bail!(
                        "restored slot {} failed its full read-back hash; do not select or boot it",
                        slot.as_str()
                    );
                }
                Ok("full partition read back and matched the backup".into())
            }

            (
                Step::VerifyInactiveRoot {
                    slot,
                    writers_artifact,
                    writers_sha256,
                    ..
                },
                RemoteOp::Exec { command },
            ) => {
                // Read-only from start to finish. This step may refuse an
                // install; it must never be able to change one.
                self.stage_artifact(
                    reporter,
                    device,
                    artifacts,
                    writers_artifact,
                    core::remote::BOOT_WRITERS_REMOTE_PATH,
                    0o444,
                    writers_sha256,
                    0.0,
                    0.25,
                )
                .await?;
                reporter.running(format!("inspecting slot {}", slot.as_str()), None);
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                if !output.stdout.contains("RMINSTALLER_BASE_VERIFIED") {
                    bail!(
                        "slot {} does not match the reviewed stock baseline this release was built \
                         against. Boot state was not changed; restore the inactive slot from its \
                         verified backup before trying again.",
                        slot.as_str()
                    );
                }
                Ok("stock files match the expected baseline".into())
            }

            (Step::NormalizeInactiveFilesystem { slot, .. }, RemoteOp::Exec { command }) => {
                reporter.running(
                    format!("repairing only inactive slot {}", slot.as_str()),
                    None,
                );
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                if !output.stdout.contains("RMINSTALLER_FILESYSTEM_NORMALIZED") {
                    bail!(
                        "preparing the filesystem on inactive slot {} did not finish. Boot state \
                         was not changed; restore that slot from the verified backup before \
                         retrying the installation.",
                        slot.as_str()
                    );
                }
                Ok("offline filesystem metadata repaired".into())
            }

            (Step::VerifyInactiveFilesystem { slot, .. }, RemoteOp::Exec { command }) => {
                reporter.running(
                    format!("checking inactive slot {} without writing", slot.as_str()),
                    None,
                );
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                if !output.stdout.contains("RMINSTALLER_FILESYSTEM_VERIFIED") {
                    bail!(
                        "inactive slot {} is not a clean filesystem after repair; do not boot it. \
                         Restore it from the verified backup before retrying.",
                        slot.as_str()
                    );
                }
                Ok("read-only filesystem check passed".into())
            }

            (
                Step::ComposeAndroidRoot {
                    slot,
                    payload_artifact,
                    payload_sha256,
                    writers_artifact,
                    writers_sha256,
                    device_env,
                    ..
                },
                RemoteOp::Exec { command },
            ) => {
                self.stage_artifact(
                    reporter,
                    device,
                    artifacts,
                    writers_artifact,
                    core::remote::BOOT_WRITERS_REMOTE_PATH,
                    0o444,
                    writers_sha256,
                    0.0,
                    0.05,
                )
                .await?;
                self.stage_artifact(
                    reporter,
                    device,
                    artifacts,
                    payload_artifact,
                    core::remote::PAYLOAD_REMOTE_PATH,
                    0o444,
                    payload_sha256,
                    0.05,
                    0.65,
                )
                .await?;
                let rendered = render_device_env(device_env)?;
                device
                    .write_remote_file(
                        core::remote::DEVICE_ENV_REMOTE_PATH,
                        rendered.as_bytes(),
                        0o600,
                    )
                    .await?;
                reporter.running(format!("building slot {}", slot.as_str()), None);
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                if !output.stdout.contains("RMINSTALLER_ROOT_COMPOSED") {
                    bail!(
                        "building Android on slot {} did not finish. Boot state was not changed, \
                         but the inactive slot may now be partially composed; use the installer recovery flow to restore it from the verified backup before retrying.",
                        slot.as_str()
                    );
                }
                Ok("payload unpacked onto the slot's stock root".into())
            }

            (
                Step::VerifyComposedRoot {
                    slot,
                    payload_artifact,
                    payload_sha256,
                    ..
                },
                RemoteOp::Exec { command },
            ) => {
                // The whole-image read-back hash is gone with the whole-image
                // write, so every file the payload placed is checked by digest
                // instead. The list is derived from the archive itself, so it
                // cannot drift from what was actually unpacked.
                let source = artifacts
                    .get(payload_artifact)
                    .ok_or_else(|| anyhow!("{payload_artifact} was not downloaded"))?
                    .clone();
                reporter.running("listing what the payload installed".into(), None);
                let seen = sha256_file(&source.path).await?;
                if seen != *payload_sha256 {
                    bail!(
                        "{payload_artifact} changed after it was verified; refusing to use it for read-back verification"
                    );
                }
                let manifest = payload_manifest(&source.path).await?;
                device
                    .write_remote_file(
                        core::remote::PAYLOAD_MANIFEST_REMOTE_PATH,
                        manifest.digests.as_bytes(),
                        0o444,
                    )
                    .await?;
                device
                    .write_remote_file(
                        core::remote::PAYLOAD_PERMISSIONS_REMOTE_PATH,
                        manifest.permissions.as_bytes(),
                        0o444,
                    )
                    .await?;
                reporter.running(format!("reading slot {} back", slot.as_str()), None);
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                if !output.stdout.contains("RMINSTALLER_ROOT_VERIFIED") {
                    bail!(
                        "slot {} does not match what was installed. Nothing has been made \
                         bootable; your stock system is untouched.",
                        slot.as_str()
                    );
                }
                Ok("every installed file read back and matched".into())
            }

            (
                Step::VerifyInstalledAndroid {
                    slot,
                    payload_manifest,
                    payload_permissions,
                    device_env,
                    ..
                },
                RemoteOp::Exec { command },
            ) => {
                device
                    .write_remote_file(
                        core::remote::PAYLOAD_MANIFEST_REMOTE_PATH,
                        payload_manifest.as_bytes(),
                        0o444,
                    )
                    .await?;
                device
                    .write_remote_file(
                        core::remote::PAYLOAD_PERMISSIONS_REMOTE_PATH,
                        payload_permissions.as_bytes(),
                        0o444,
                    )
                    .await?;
                let rendered = render_device_env(device_env)?;
                device
                    .write_remote_file(
                        core::remote::DEVICE_ENV_REMOTE_PATH,
                        rendered.as_bytes(),
                        0o600,
                    )
                    .await?;
                reporter.running(
                    format!(
                        "hashing the installed host and runtime on slot {}",
                        slot.as_str()
                    ),
                    None,
                );
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                if output.status != 0
                    || !output
                        .stdout
                        .lines()
                        .any(|line| line == "RMINSTALLER_ANDROID_INSTALL_VERIFIED")
                {
                    bail!(
                        "slot {} or its Android runtime does not exactly match the signed release; no boot state changed",
                        slot.as_str()
                    );
                }
                Ok("installed host and runtime match the signed release".into())
            }

            (Step::SettleExistingAndroidStorage { replace, .. }, RemoteOp::Exec { command }) => {
                reporter.running(
                    if *replace {
                        "removing Android app data left by an earlier installation".into()
                    } else {
                        "checking Android app data left by an earlier installation".into()
                    },
                    None,
                );
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                let outcome = android_storage_outcome(output.status, &output.stdout);
                self.record_android_storage(*replace, &output.stdout, output.status, &outcome);
                match outcome? {
                    AndroidStorage::Absent => {
                        Ok("no earlier Android app data on the tablet".into())
                    }
                    AndroidStorage::Kept => Ok("existing Android app data checked and kept".into()),
                    AndroidStorage::Repaired => {
                        Ok("existing Android app data repaired, checked and kept".into())
                    }
                    AndroidStorage::Removed => Ok("existing Android app data removed".into()),
                    AndroidStorage::Created => {
                        bail!("the tablet created Android storage during a check that must not create it")
                    }
                }
            }

            (Step::CreateAndroidStorage { size_bytes, .. }, RemoteOp::Exec { command }) => {
                reporter.running(
                    format!(
                        "preparing {} GB of Android storage",
                        size_bytes / 1_000_000_000
                    ),
                    None,
                );
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                let outcome = android_storage_outcome(output.status, &output.stdout);
                self.record_android_storage(false, &output.stdout, output.status, &outcome);
                match outcome? {
                    AndroidStorage::Kept => Ok("kept verified existing Android storage".into()),
                    AndroidStorage::Repaired => {
                        Ok("repaired, checked and kept existing Android storage".into())
                    }
                    AndroidStorage::Created => Ok("created and checked".into()),
                    AndroidStorage::Absent | AndroidStorage::Removed => {
                        bail!("could not create the Android storage filesystem on the tablet")
                    }
                }
            }

            (
                Step::InstallRuntimeAsset {
                    artifact,
                    destination,
                    sha256,
                },
                RemoteOp::UploadFile { mode, .. },
            ) => {
                // Reinstalls are common (the update path ends in one), so an
                // asset the tablet already holds byte-for-byte is not moved
                // again. The remote hash decides, not the filename.
                match device.remote_file_sha256(destination).await?.as_deref() {
                    Some(existing) if existing == sha256 => {
                        return Ok("already present and verified".into())
                    }
                    // A runtime layer only boots beside the exact image that
                    // pins it, so the copy being replaced may be the only one
                    // matching the slot's current system. Rotate it aside
                    // instead of destroying it, so an aborted install cannot
                    // leave the slot without its matching runtime layer.
                    Some(existing) => {
                        let parent = std::path::Path::new(destination)
                            .parent()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        let extension = std::path::Path::new(destination)
                            .extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_default();
                        device
                            .exec(&format!(
                                "mv '{destination}' '{parent}/rollback-{existing}{extension}'"
                            ))
                            .await?
                            .ok()?;
                    }
                    None => {}
                }
                self.upload_artifact(
                    reporter,
                    device,
                    artifacts,
                    artifact,
                    destination,
                    mode,
                    sha256,
                )
                .await
            }

            (
                Step::StageSlotTool {
                    artifact,
                    destination,
                    sha256,
                },
                RemoteOp::UploadFile { mode, .. },
            ) => {
                // Staged in tmpfs; nothing to preserve.
                if device.remote_file_sha256(destination).await?.as_deref() == Some(sha256) {
                    return Ok("already present and verified".into());
                }
                self.upload_artifact(
                    reporter,
                    device,
                    artifacts,
                    artifact,
                    destination,
                    mode,
                    sha256,
                )
                .await
            }

            (
                Step::BootAndroid {
                    android_slot: expect_slot,
                    timeout_s,
                    ..
                },
                RemoteOp::Exec { command },
            ) => {
                reporter.running(
                    "preparing one-time access for the post-reboot health check".into(),
                    None,
                );
                device
                    .prepare_reboot_access()
                    .await
                    .context("could not prepare one-time post-reboot access")?;
                let queued = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await;
                let marker_seen = queued
                    .as_ref()
                    .map(|output| {
                        output
                            .stdout
                            .lines()
                            .any(|line| line == REBOOT_QUEUED_MARKER)
                    })
                    .unwrap_or(false);
                // The restart closes this connection, and it can do so before
                // the confirming line arrives. A transaction that ended with
                // the connection is therefore not judged by the missing line
                // but by where the tablet comes back; only one that answered
                // without confirming has demonstrably not restarted.
                let connection_ended = queued.is_err();
                if !marker_seen && !connection_ended {
                    let _ = device.clear_reboot_access().await;
                    bail!("the selector/reboot transaction did not prove reboot was queued; its rollback trap should restore stock, but selector state must be inspected before retrying");
                }
                if let Some(log) = &self.diagnostics {
                    log.record(
                        "boot_transaction_ended",
                        serde_json::json!({
                            "restart_confirmed": marker_seen,
                            "connection_ended_first": connection_ended,
                        }),
                    );
                }
                reporter.running(
                    if marker_seen {
                        "Restart requested; waiting for the USB connection to return".into()
                    } else {
                        "The connection closed while the restart was requested; waiting to see which system starts".into()
                    },
                    None,
                );
                device.disconnect().await;
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(*timeout_s as u64);
                reporter.running(
                    "rebooting; if the stock passcode pad appears, unlock it on the tablet (never enter the passcode here)".into(),
                    None,
                );
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                loop {
                    reporter.running("waiting for the tablet to come back; unlock the stock passcode pad on the tablet if shown".into(), None);
                    if device.reconnect().await.is_ok() {
                        let slot = device
                            .exec(&format!("cat {}/root_part", facts.lpgpr_dir))
                            .await
                            .and_then(|output| Ok(output.ok()?.to_string()));
                        match slot {
                            Ok(seen) if seen == expect_slot.as_str() => {
                                return Ok(format!("back on slot {seen}"));
                            }
                            Ok(seen) => {
                                // Stock is running and reachable: the one-time
                                // access for the health check has no use left.
                                let _ = device.clear_reboot_access().await;
                                if marker_seen {
                                    bail!(
                                        "the tablet came back on slot {seen} instead of slot {}. It \
                                         fell back to the stock system; Android did not take.",
                                        expect_slot.as_str()
                                    );
                                }
                                bail!(
                                    "the restart into Android was not confirmed before the tablet \
                                     stopped answering, and the tablet is running stock slot {seen}. \
                                     Android slot {} was not started; nothing else was changed.",
                                    expect_slot.as_str()
                                );
                            }
                            Err(_) => {}
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        bail!(
                            "the tablet did not come back within {timeout_s}s. If it stays \
                             dark, use the documented forced-restart procedure. This first \
                             boot was armed for one attempt, so the restart will select the \
                             untouched stock slot if Android was not acknowledged healthy."
                        );
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }

            (
                Step::ConfirmAndroidHealthy {
                    android_slot,
                    timeout_s,
                },
                RemoteOp::Exec { command },
            ) => {
                // Android's own boot takes a while after the host answers.
                // Poll rather than judge the first probe.
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(*timeout_s as u64);
                loop {
                    reporter.running("waiting for Android to come up; unlock the stock passcode pad on the tablet if shown".into(), None);
                    if device.reconnect().await.is_ok() {
                        if let Ok(output) = device
                            .exec(&format!("cat {}/root_part", facts.lpgpr_dir))
                            .await
                        {
                            let seen = output.ok()?.to_string();
                            if seen != android_slot.as_str() {
                                bail!(
                                    "the tablet returned to stock slot {seen} before Android became \
                                     healthy. The inactive Android slot recorded a boot failure; \
                                     preserve the diagnostic log and do not retry until the cause \
                                     is fixed."
                                );
                            }
                        }
                        if let Ok(output) = device
                            .exec_with_progress(&command, &mut |detail| {
                                reporter.running(detail.into(), None)
                            })
                            .await
                        {
                            if output.status == 0
                                && output
                                    .stdout
                                    .lines()
                                    .any(|line| line == "RMINSTALLER_ANDROID_HEALTHY")
                            {
                                reporter.running(
                                    "Android is healthy; removing one-time reboot access".into(),
                                    None,
                                );
                                device
                                    .clear_reboot_access()
                                    .await
                                    .context("could not remove one-time post-reboot access")?;
                                return Ok("host stack and Android framework acknowledged".into());
                            }
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        bail!(
                            "Android did not report healthy within {timeout_s}s. Its failure \
                             counter was not acknowledged; preserve the log and restart once \
                             to let the one-attempt first-boot guard select untouched stock."
                        );
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }

            (
                Step::RemoveAndroidRuntime {
                    runtime_root,
                    delete_user_data,
                },
                RemoteOp::Exec { command },
            ) => {
                let channel =
                    core::plan::uninstall_runtime_channel(facts).map_err(anyhow::Error::msg)?;
                if runtime_root != &format!("/home/root/.local/share/remarkable-android/{channel}")
                {
                    bail!("Android cleanup target is not bound to the reviewed tablet");
                }
                if let Some(log) = &self.diagnostics {
                    log.record(
                        "android_runtime_removal_started",
                        serde_json::json!({
                            "runtime_channel": channel, "delete_android_data": delete_user_data,
                        }),
                    );
                }
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                let text = output.ok()?;
                if !text
                    .lines()
                    .any(|line| line == "RMINSTALLER_RUNTIME_REMOVED")
                    || (*delete_user_data
                        && !text
                            .lines()
                            .any(|line| line == "RMINSTALLER_USERDATA_REMOVED"))
                {
                    bail!("Android runtime removal did not confirm the requested cleanup");
                }
                if let Some(log) = &self.diagnostics {
                    log.record("android_runtime_removal_verified", serde_json::json!({
                        "runtime_channel": channel, "userdata_absence_verified": delete_user_data,
                    }));
                }
                Ok(if *delete_user_data {
                    "Android runtime and app-data removal verified."
                } else {
                    "Android runtime removed; app data retained."
                }
                .into())
            }
            (_, RemoteOp::Exec { command }) => {
                let output = device
                    .exec_with_progress(&command, &mut |detail| {
                        reporter.running(detail.into(), None)
                    })
                    .await?;
                Ok(output.ok()?.lines().last().unwrap_or("done").to_string())
            }

            (step, op) => bail!("no executor for {:?} / {:?}", step.title(), op),
        }
    }

    async fn wait_for_download_retry(
        &self,
        reporter: &Reporter<'_>,
        policy: DownloadRetryPolicy,
        retry: DownloadRetry<'_>,
    ) -> Result<()> {
        let delay = policy.delay(retry.attempt);
        let wait_text = if delay.as_secs() == 0 {
            "in a moment".to_string()
        } else if delay.as_secs() == 1 {
            "in 1 second".to_string()
        } else {
            format!("in {} seconds", delay.as_secs())
        };
        reporter.running_with_rate(
            format!(
                "internet connection interrupted at {:.1} of {:.1} MB; retrying automatically {wait_text}",
                retry.written as f64 / 1_000_000.0,
                retry.size_bytes as f64 / 1_000_000.0,
            ),
            Some((retry.written as f64 / retry.size_bytes.max(1) as f64) / 2.0),
            Some(0),
        );
        if let Some(log) = &self.diagnostics {
            log.record(
                "download_retry_scheduled",
                serde_json::json!({
                    "attempt": retry.attempt,
                    "delay_ms": delay.as_millis(),
                    "downloaded_bytes": retry.written,
                    "declared_bytes": retry.size_bytes,
                    "reason": retry.reason,
                }),
            );
        }
        if let Some(flag) = self.cancellation.as_ref() {
            tokio::select! {
                _ = flag.cancelled() => {
                    let _ = tokio::fs::remove_file(retry.partial).await;
                    bail!("installation cancelled because the installer window was closed");
                }
                _ = tokio::time::sleep(delay) => {}
            }
        } else {
            tokio::time::sleep(delay).await;
        }
        if let Err(error) = self.ensure_not_cancelled() {
            let _ = tokio::fs::remove_file(retry.partial).await;
            return Err(error);
        }
        reporter.running_with_rate(
            format!(
                "reconnecting; {:.1} of {:.1} MB is safely retained",
                retry.written as f64 / 1_000_000.0,
                retry.size_bytes as f64 / 1_000_000.0,
            ),
            Some((retry.written as f64 / retry.size_bytes.max(1) as f64) / 2.0),
            Some(0),
        );
        Ok(())
    }

    /// Download with cache reuse, automatic reconnect/resume, then verify. A
    /// file already in the cache with the right digest is used as-is: the root
    /// image is 4 GiB and users are on domestic connections, so a re-run must
    /// not mean a re-download.
    async fn download(
        &self,
        reporter: &Reporter<'_>,
        url: &str,
        expected_sha256: &str,
        size_bytes: u64,
    ) -> Result<PathBuf> {
        let client = reqwest::Client::builder()
            .user_agent("rm-android-installer")
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
            .read_timeout(DOWNLOAD_READ_TIMEOUT)
            .build()?;
        self.download_with_client(
            reporter,
            url,
            expected_sha256,
            size_bytes,
            &client,
            DownloadTransport {
                retry: DownloadRetryPolicy::default(),
            },
        )
        .await
    }

    async fn download_with_client(
        &self,
        reporter: &Reporter<'_>,
        url: &str,
        expected_sha256: &str,
        size_bytes: u64,
        client: &reqwest::Client,
        transport: DownloadTransport,
    ) -> Result<PathBuf> {
        self.ensure_not_cancelled()?;
        let parsed_url = reqwest::Url::parse(url).context("artifact URL is malformed")?;
        let filename = parsed_url
            .path_segments()
            .and_then(Iterator::last)
            .filter(|name| {
                !name.is_empty()
                    && *name != "."
                    && *name != ".."
                    && name.chars().all(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_')
                    })
            })
            .ok_or_else(|| anyhow!("artifact URL has no safe cache basename"))?;
        let destination = self.cache_dir.join(filename);
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        if let Some(cached_size) = regular_file_size(&destination)? {
            reporter.running("verifying the cached copy".into(), Some(0.0));
            if let Some(log) = &self.diagnostics {
                log.record(
                    "download_cache_candidate_found",
                    serde_json::json!({ "declared_bytes": size_bytes }),
                );
            }
            if cached_size == size_bytes {
                let digest = sha256_file_with_progress(&destination, |done, all| {
                    reporter.running(
                        format!(
                            "verifying cached copy: {} of {} MB",
                            done / 1_000_000,
                            all / 1_000_000
                        ),
                        Some(done as f64 / all.max(1) as f64),
                    );
                })
                .await?;
                self.ensure_not_cancelled()?;
                if digest == expected_sha256 {
                    if let Some(log) = &self.diagnostics {
                        log.record(
                            "download_cache_hit",
                            serde_json::json!({
                                "declared_bytes": size_bytes,
                                "size_verified": true,
                                "sha256_verified": true,
                            }),
                        );
                    }
                    return Ok(destination);
                }
            }
            if let Some(log) = &self.diagnostics {
                log.record(
                    "download_cache_rejected",
                    serde_json::json!({
                        "declared_bytes": size_bytes,
                        "reason": "size_or_sha256_mismatch",
                    }),
                );
            }
            tokio::fs::remove_file(&destination).await?;
        }
        let partial = destination.with_file_name(format!(
            "{}.partial",
            destination
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        ));
        let mut written = match regular_file_size(&partial)? {
            Some(length) if length <= size_bytes => length,
            Some(_) => {
                tokio::fs::remove_file(&partial).await?;
                0
            }
            None => 0,
        };
        if written > 0 {
            harden_file(&partial).await?;
            reporter.running(
                format!(
                    "resuming a previous download at {:.1} of {:.1} MB",
                    written as f64 / 1_000_000.0,
                    size_bytes as f64 / 1_000_000.0,
                ),
                Some((written as f64 / size_bytes.max(1) as f64) / 2.0),
            );
            if let Some(log) = &self.diagnostics {
                log.record(
                    "download_partial_found",
                    serde_json::json!({
                        "downloaded_bytes": written,
                        "declared_bytes": size_bytes,
                    }),
                );
            }
        }

        let cancellation = self.cancellation.clone();
        let mut validator: Option<reqwest::header::HeaderValue> = None;
        let mut retry_attempt = 0_u32;
        let mut waiting_for_recovery = false;

        let mut received_data = false;
        while written < size_bytes {
            if let Err(error) = self.ensure_not_cancelled() {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(error);
            }
            let range = (written > 0).then(|| format!("bytes={written}-"));
            let mut request = client.get(parsed_url.clone());
            if let Some(range) = range.as_ref() {
                request = request.header(reqwest::header::RANGE, range);
            }
            if let Some(value) = validator.as_ref() {
                request = request.header(reqwest::header::IF_RANGE, value.clone());
            }
            let request = request.header(reqwest::header::ACCEPT_ENCODING, "identity");
            let send = request.send();
            let response_result = if let Some(flag) = cancellation.as_ref() {
                tokio::select! {
                    _ = flag.cancelled() => {
                        let _ = tokio::fs::remove_file(&partial).await;
                        bail!("installation cancelled because the installer window was closed");
                    }
                    result = send => result,
                }
            } else {
                send.await
            };
            let mut response = match response_result {
                Ok(response) => response,
                Err(error) if transient_download_error(&error) => {
                    retry_attempt = retry_attempt.saturating_add(1);
                    waiting_for_recovery = true;
                    self.wait_for_download_retry(
                        reporter,
                        transport.retry,
                        DownloadRetry {
                            partial: &partial,
                            written,
                            size_bytes,
                            attempt: retry_attempt,
                            reason: "request_error",
                        },
                    )
                    .await?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let status = response.status();
            if transient_download_status(status) {
                retry_attempt = retry_attempt.saturating_add(1);
                waiting_for_recovery = true;
                self.wait_for_download_retry(
                    reporter,
                    transport.retry,
                    DownloadRetry {
                        partial: &partial,
                        written,
                        size_bytes,
                        attempt: retry_attempt,
                        reason: "temporary_http_status",
                    },
                )
                .await?;
                continue;
            }
            if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && written > 0 {
                let file = open_download_partial(&partial, false)?;
                harden_file(&partial).await?;
                file.sync_all().await?;
                drop(file);
                written = 0;
                validator = None;
                reporter.running(
                    "the server could not resume this file; restarting its download safely".into(),
                    Some(0.0),
                );
                if let Some(log) = &self.diagnostics {
                    log.record(
                        "download_resume_restarted",
                        serde_json::json!({ "reason": "range_not_satisfiable" }),
                    );
                }
                continue;
            }
            response.error_for_status_ref()?;
            if status != reqwest::StatusCode::OK && status != reqwest::StatusCode::PARTIAL_CONTENT {
                bail!("the download server returned unexpected HTTP {status}");
            }

            let response_validator = download_validator(response.headers());
            let append = status == reqwest::StatusCode::PARTIAL_CONTENT;
            if append {
                if written == 0 {
                    bail!(
                        "the download server returned a partial response without a resume request"
                    );
                }
                let range_length = content_range_length(response.headers(), written, size_bytes)?;
                if response
                    .content_length()
                    .is_some_and(|length| length != range_length)
                {
                    bail!("the resumed download response has an inconsistent length");
                }
                if validator.is_some()
                    && response_validator.is_some()
                    && validator != response_validator
                {
                    let file = open_download_partial(&partial, false)?;
                    harden_file(&partial).await?;
                    file.sync_all().await?;
                    drop(file);
                    written = 0;
                    validator = None;
                    reporter.running(
                        "the published file changed while reconnecting; restarting its verified download"
                            .into(),
                        Some(0.0),
                    );
                    if let Some(log) = &self.diagnostics {
                        log.record(
                            "download_resume_restarted",
                            serde_json::json!({ "reason": "validator_changed" }),
                        );
                    }
                    continue;
                }
            } else if written > 0 {
                let retained = written;
                written = 0;
                validator = None;
                reporter.running(
                    "the server does not support resuming this file; restarting its download safely"
                        .into(),
                    Some(0.0),
                );
                if let Some(log) = &self.diagnostics {
                    log.record(
                        "download_resume_restarted",
                        serde_json::json!({
                            "reason": "range_ignored",
                            "discarded_bytes": retained,
                        }),
                    );
                }
            }
            if !append {
                if response
                    .content_length()
                    .is_some_and(|length| length > size_bytes)
                {
                    bail!("the download response exceeds its signed size");
                }
                validator = response_validator;
            } else if validator.is_none() {
                validator = response_validator;
            }

            let mut file = open_download_partial(&partial, append)?;
            harden_file(&partial).await?;
            let mut rate = DownloadRate::new(Instant::now());
            let mut stream_interrupted = false;
            loop {
                let next_chunk = if let Some(flag) = cancellation.as_ref() {
                    tokio::select! {
                        _ = flag.cancelled() => {
                            drop(file);
                            let _ = tokio::fs::remove_file(&partial).await;
                            bail!("installation cancelled because the installer window was closed");
                        }
                        result = response.chunk() => result,
                    }
                } else {
                    response.chunk().await
                };
                let chunk = match next_chunk {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(error) if transient_download_error(&error) => {
                        stream_interrupted = true;
                        break;
                    }
                    Err(error) => return Err(error.into()),
                };
                if let Err(error) = self.ensure_not_cancelled() {
                    drop(file);
                    let _ = tokio::fs::remove_file(&partial).await;
                    return Err(error);
                }
                if chunk.is_empty() {
                    continue;
                }
                received_data = true;
                file.write_all(&chunk).await?;
                written = written.saturating_add(chunk.len() as u64);
                if written > size_bytes {
                    drop(file);
                    let _ = tokio::fs::remove_file(&partial).await;
                    bail!("the download exceeded its declared {size_bytes} byte size");
                }
                let bytes_per_second = rate.observe(Instant::now(), chunk.len() as u64);
                reporter.running_with_rate(
                    format!(
                        "downloading: {:.1} of {:.1} MB",
                        written as f64 / 1_000_000.0,
                        size_bytes as f64 / 1_000_000.0,
                    ),
                    Some((written as f64 / size_bytes.max(1) as f64) / 2.0),
                    bytes_per_second,
                );
                retry_attempt = 0;
                if waiting_for_recovery {
                    waiting_for_recovery = false;
                    if let Some(log) = &self.diagnostics {
                        log.record(
                            "download_connection_recovered",
                            serde_json::json!({
                                "resumed_at_bytes": written.saturating_sub(chunk.len() as u64),
                            }),
                        );
                    }
                }
            }
            file.sync_all().await?;
            drop(file);
            if stream_interrupted || written < size_bytes {
                retry_attempt = retry_attempt.saturating_add(1);
                waiting_for_recovery = true;
                self.wait_for_download_retry(
                    reporter,
                    transport.retry,
                    DownloadRetry {
                        partial: &partial,
                        written,
                        size_bytes,
                        attempt: retry_attempt,
                        reason: if stream_interrupted {
                            "body_error"
                        } else {
                            "early_eof"
                        },
                    },
                )
                .await?;
            }
        }

        let downloaded_sha256 = sha256_file_with_progress(&partial, |done, all| {
            reporter.running(
                format!(
                    "verifying download: {} of {} MB",
                    done / 1_000_000,
                    all / 1_000_000
                ),
                Some(0.5 + (done as f64 / all.max(1) as f64) / 2.0),
            );
        })
        .await?;
        self.ensure_not_cancelled()?;
        if downloaded_sha256 != expected_sha256 {
            tokio::fs::remove_file(&partial).await.ok();
            bail!("the download was corrupted or tampered with (digest mismatch)");
        }
        if regular_file_size(&destination)?.is_some() {
            bail!("the verified cache destination appeared during download");
        }
        tokio::fs::rename(&partial, &destination).await?;
        sync_parent(&destination)?;
        if received_data {
            reporter
                .sink
                .on_usage(crate::usage::UsageSignal::ArtifactDownloaded);
        }
        Ok(destination)
    }

    /// Put a release artifact in tmpfs for a composition script to consume.
    /// Same digest-checked upload path as an installed asset; the difference
    /// is only that nothing here outlives the reboot.
    #[allow(clippy::too_many_arguments)] // explicit artifact, remote target, mode, and signed digest
    async fn stage_artifact<D: DeviceTransport + ?Sized>(
        &self,
        reporter: &Reporter<'_>,
        device: &mut D,
        artifacts: &HashMap<String, VerifiedArtifact>,
        artifact: &str,
        destination: &str,
        mode: u32,
        expected_sha256: &str,
        progress_start: f64,
        progress_end: f64,
    ) -> Result<()> {
        let source = artifacts
            .get(artifact)
            .ok_or_else(|| anyhow!("{artifact} was not downloaded"))?;
        if source.sha256 != expected_sha256 {
            bail!("{artifact} is not bound to the signed plan digest");
        }
        // The file may have sat on disk between runs. This digest is the last
        // thing standing between a corrupted download and a written slot.
        let span = (progress_end - progress_start).max(0.0);
        let local_end = progress_start + span * 0.3;
        let transfer_end = progress_start + span * 0.9;
        let digest = sha256_file_with_progress(&source.path, |done, all| {
            reporter.running(
                format!(
                    "checking {artifact}: {} of {} MB",
                    done / 1_000_000,
                    all / 1_000_000
                ),
                Some(progress_start + span * 0.3 * (done as f64 / all.max(1) as f64)),
            );
        })
        .await?;
        if digest != expected_sha256 {
            bail!("{artifact} changed after it was verified; refusing to stage it");
        }
        if device.remote_file_sha256(destination).await?.as_deref() == Some(expected_sha256) {
            reporter.running(format!("{artifact} is already staged"), Some(progress_end));
            return Ok(());
        }
        let mut report_progress = |done: u64, all: u64| {
            reporter.running(
                format!(
                    "sending {artifact}: {} of {} MB",
                    done / 1_000_000,
                    all / 1_000_000
                ),
                Some(local_end + (transfer_end - local_end) * (done as f64 / all.max(1) as f64)),
            );
        };
        device
            .upload(
                &source.path,
                destination,
                mode,
                expected_sha256,
                &mut report_progress,
            )
            .await?;
        reporter.running(
            format!("{artifact} staged and verified"),
            Some(progress_end),
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // explicit artifact, persistent target, mode, and signed digest
    async fn upload_artifact<D: DeviceTransport + ?Sized>(
        &self,
        reporter: &Reporter<'_>,
        device: &mut D,
        artifacts: &HashMap<String, VerifiedArtifact>,
        artifact: &str,
        destination: &str,
        mode: u32,
        sha256: &str,
    ) -> Result<String> {
        let source = artifacts
            .get(artifact)
            .ok_or_else(|| anyhow!("{artifact} was not downloaded"))?;
        if source.sha256 != sha256 {
            bail!("{artifact} is not bound to the signed plan digest");
        }
        self.ensure_not_cancelled()?;
        // Re-read the local file immediately before transfer. A cached file
        // may have been altered after download verification; the tablet also
        // verifies the received copy, closing the transfer-time boundary.
        let digest = sha256_file_with_progress(&source.path, |done, all| {
            reporter.running(
                format!(
                    "checking {artifact}: {} of {} MB",
                    done / 1_000_000,
                    all / 1_000_000
                ),
                Some(0.3 * (done as f64 / all.max(1) as f64)),
            );
        })
        .await?;
        self.ensure_not_cancelled()?;
        if digest != sha256 {
            bail!("{artifact} changed after it was verified; refusing to upload it");
        }
        let mut report_progress = |done: u64, all: u64| {
            reporter.running(
                format!(
                    "sending {artifact}: {} of {} MB",
                    done / 1_000_000,
                    all / 1_000_000
                ),
                Some(0.3 + (done as f64 / all.max(1) as f64) * 0.6),
            );
        };
        device
            .upload(
                &source.path,
                destination,
                mode,
                sha256,
                &mut report_progress,
            )
            .await?;
        self.ensure_not_cancelled()?;
        reporter.running(
            "transfer complete; digest verified on the tablet".into(),
            Some(0.98),
        );
        Ok("installed and verified".into())
    }
}

/// Render `/etc/remarkable-android/device.env`. Keys are sorted because the
/// map is a `BTreeMap`, so the same facts always produce the same bytes and a
/// re-run can tell "unchanged" from "different".
fn render_device_env(values: &std::collections::BTreeMap<String, String>) -> Result<String> {
    let mut text = String::new();
    for (key, value) in values {
        if !key.starts_with("RM_")
            || !key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            || value.contains(['\0', '\n', '\r'])
        {
            bail!("device environment contains an unsafe key or control character");
        }
        text.push_str(key);
        text.push_str("='");
        text.push_str(&value.replace('\'', "'\\''"));
        text.push_str("'\n");
    }
    Ok(text)
}

/// Build a `sha256sum -c` list covering every regular file in the payload
/// archive, with paths relative to the root it was unpacked into.
///
/// Deriving this from the archive rather than shipping it alongside means the
/// check cannot drift from what was actually installed, and it is what stands
/// in for the whole-image read-back hash now that no whole image is written.
///
/// The reader handles the bounded GNU format emitted by the release build:
/// long names, directories, safe relative symlinks, and regular files. It
/// rejects hard links, device nodes, FIFOs, absolute/out-of-root symlinks,
/// duplicate members, and files nested under a prior symlink before root tar
/// ever sees the archive.
async fn payload_file_digests(archive: &std::path::Path) -> Result<String> {
    Ok(payload_manifest(archive).await?.digests)
}

pub struct PayloadManifest {
    pub digests: String,
    pub permissions: String,
}

pub async fn payload_manifest(archive: &std::path::Path) -> Result<PayloadManifest> {
    use std::io::Read;

    let archive = archive.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<PayloadManifest> {
        let file = std::fs::File::open(&archive)
            .with_context(|| format!("cannot open {}", archive.display()))?;
        let mut reader = std::io::BufReader::new(file);
        let mut header = [0u8; BLOCK];
        let mut long_name: Option<String> = None;
        let mut lines: Vec<String> = Vec::new();
        let mut permissions: Vec<String> = Vec::new();
        let mut members = std::collections::BTreeSet::new();
        let mut symlinks = std::collections::BTreeSet::new();

        loop {
            if reader.read_exact(&mut header).is_err() {
                bail!("the host payload archive ended mid-header");
            }
            if header.iter().all(|byte| *byte == 0) {
                break;
            }
            validate_tar_checksum(&header)?;
            let size = octal_field(&header[124..136])?;
            let padded = size.div_ceil(BLOCK as u64) * BLOCK as u64;
            let kind = header[156];

            if kind == b'L' {
                if size == 0 || size > 1024 * 1024 {
                    bail!("the host payload archive has an invalid GNU long-name record");
                }
                let mut name = vec![0u8; padded as usize];
                reader.read_exact(&mut name)?;
                name.truncate(size as usize);
                while name.last() == Some(&0) {
                    name.pop();
                }
                long_name = Some(
                    String::from_utf8(name)
                        .context("the host payload archive has a non-UTF-8 long name")?,
                );
                continue;
            }

            let name = match long_name.take() {
                Some(name) => name,
                None => {
                    let stem = trimmed(&header[0..100])?;
                    let prefix = trimmed(&header[345..500])?;
                    if prefix.is_empty() {
                        stem
                    } else {
                        format!("{prefix}/{stem}")
                    }
                }
            };

            let mode = octal_field(&header[100..108])?;
            let uid = octal_field(&header[108..116])?;
            let gid = octal_field(&header[116..124])?;
            if uid != 0 || gid != 0 {
                bail!("the host payload has non-root ownership at {name}");
            }
            if (kind == b'5' && mode != 0o755)
                || ((kind == b'0' || kind == 0) && !matches!(mode, 0o444 | 0o644 | 0o555 | 0o755))
            {
                bail!("the host payload has unsafe deployment permissions {mode:04o} at {name}");
            }
            if (name == "./" || name == ".") && kind == b'5' && size == 0 {
                if !members.insert(".".into()) {
                    bail!("the host payload archive repeats its root directory");
                }
                permissions.push("755 d .".into());
                continue;
            }
            if name.ends_with('/') && kind != b'5' {
                bail!("the host payload archive has a non-directory name ending in '/'");
            }
            let relative = safe_archive_path(&name)?;
            if !members.insert(relative.clone()) {
                bail!("the host payload archive repeats member {relative}");
            }
            let mut ancestor = std::path::Path::new(&relative).parent();
            while let Some(path) = ancestor {
                if symlinks.contains(path.to_string_lossy().as_ref()) {
                    bail!(
                        "the host payload archive writes through prior symlink {}",
                        path.display()
                    );
                }
                ancestor = path.parent();
            }

            if kind == b'5' {
                if size != 0 {
                    bail!("the host payload archive has a directory with file data");
                }
                permissions.push(format!("{mode:o} d {relative}"));
                continue;
            }
            if kind == b'2' {
                if size != 0 {
                    bail!("the host payload archive has a symlink with file data");
                }
                let child_prefix = format!("{relative}/");
                if members
                    .iter()
                    .any(|member| member.starts_with(&child_prefix))
                {
                    bail!(
                        "the host payload archive replaces a prior directory with symlink {relative}"
                    );
                }
                let target = trimmed(&header[157..257])?;
                validate_symlink_target(&relative, &target)?;
                symlinks.insert(relative);
                continue;
            }
            if kind != b'0' && kind != 0 {
                bail!(
                    "the host payload archive contains unsupported entry type 0x{kind:02x} at {relative}"
                );
            }
            permissions.push(format!("{mode:o} f {relative}"));

            let mut hasher = <Sha256 as Digest>::new();
            let mut left = size;
            let mut buffer = vec![0u8; 256 * 1024];
            while left > 0 {
                let want = buffer.len().min(left as usize);
                reader.read_exact(&mut buffer[..want])?;
                Digest::update(&mut hasher, &buffer[..want]);
                left -= want as u64;
            }
            std::io::copy(
                &mut reader.by_ref().take(padded - size),
                &mut std::io::sink(),
            )?;
            lines.push(format!(
                "{}  {relative}",
                hex::encode(Digest::finalize(hasher))
            ));
        }

        if lines.is_empty() {
            bail!("the host payload archive contains no files");
        }
        lines.sort();
        lines.push(String::new());
        permissions.sort();
        permissions.push(String::new());
        Ok(PayloadManifest { digests: lines.join("\n"), permissions: permissions.join("\n") })
    })
    .await?
}

const BLOCK: usize = 512;

fn safe_archive_path(name: &str) -> Result<String> {
    let relative = name.trim_start_matches("./").trim_end_matches('/');
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\0')
        || !relative
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+'))
        || relative
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        bail!("the host payload archive contains an unsafe path: {name}");
    }
    Ok(relative.to_string())
}

fn validate_symlink_target(link: &str, target: &str) -> Result<()> {
    if target.is_empty() || target.starts_with('/') || target.contains('\0') {
        bail!("the host payload archive contains an unsafe symlink {link} -> {target}");
    }
    let mut depth = std::path::Path::new(link)
        .parent()
        .map(|path| path.components().count())
        .unwrap_or(0);
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." if depth == 0 => {
                bail!("the host payload archive contains an escaping symlink {link} -> {target}")
            }
            ".." => depth -= 1,
            _ => depth += 1,
        }
    }
    Ok(())
}

fn trimmed(field: &[u8]) -> Result<String> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    Ok(std::str::from_utf8(&field[..end])
        .context("the host payload archive contains non-UTF-8 header text")?
        .to_string())
}

fn octal_field(field: &[u8]) -> Result<u64> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    let text = std::str::from_utf8(&field[..end])
        .context("the host payload archive has a non-ASCII octal field")?
        .trim();
    if text.is_empty() {
        return Ok(0);
    }
    if !text.bytes().all(|byte| matches!(byte, b'0'..=b'7')) {
        bail!("the host payload archive has a non-octal field: {text:?}");
    }
    u64::from_str_radix(text, 8)
        .with_context(|| format!("the host payload archive has a malformed size field: {text:?}"))
}

fn validate_tar_checksum(header: &[u8; BLOCK]) -> Result<()> {
    let expected = octal_field(&header[148..156])?;
    let actual: u64 = header
        .iter()
        .enumerate()
        .map(|(index, byte)| {
            if (148..156).contains(&index) {
                u64::from(b' ')
            } else {
                u64::from(*byte)
            }
        })
        .sum();
    if expected != actual {
        bail!("the host payload archive has an invalid header checksum ({expected} != {actual})");
    }
    Ok(())
}

#[cfg(test)]
mod payload_tests {
    use super::{payload_file_digests, payload_manifest};

    const BLOCK: usize = 512;

    fn checksum(block: &mut [u8]) {
        block[148..156].copy_from_slice(b"        ");
        let sum: u32 = block.iter().map(|b| *b as u32).sum();
        let checksum = format!("{sum:06o}\0 ");
        block[148..156].copy_from_slice(checksum.as_bytes());
    }

    /// One GNU-format tar header with the same checksum the runtime parser and
    /// stock `tar` both require.
    fn header(name: &str, size: usize, kind: u8) -> Vec<u8> {
        let mut block = vec![0u8; BLOCK];
        block[..name.len().min(100)].copy_from_slice(&name.as_bytes()[..name.len().min(100)]);
        block[100..107].copy_from_slice(if kind == b'5' { b"0000755" } else { b"0000644" });
        block[108..115].copy_from_slice(b"0000000");
        block[116..123].copy_from_slice(b"0000000");
        let octal = format!("{size:011o}");
        block[124..135].copy_from_slice(octal.as_bytes());
        block[136..147].copy_from_slice(b"00000000000");
        block[156] = kind;
        block[257..263].copy_from_slice(b"ustar ");
        block[263..265].copy_from_slice(b" \0");
        checksum(&mut block);
        block
    }

    fn payload(archive: &mut Vec<u8>, bytes: &[u8]) {
        archive.extend_from_slice(bytes);
        let padding = (BLOCK - bytes.len() % BLOCK) % BLOCK;
        archive.extend(std::iter::repeat_n(0u8, padding));
    }

    #[tokio::test]
    async fn rejects_restrictive_directories_files_and_wrong_ownership() {
        for (name, kind, mode, uid, gid) in [
            ("./", b'5', 0o700, 0, 0),
            ("./usr/sbin/", b'5', 0o700, 0, 0),
            ("./var/", b'5', 0o777, 0, 0),
            ("./usr/bin/tool", b'0', 0o700, 0, 0),
            ("./usr/bin/tool", b'0', 0o4755, 0, 0),
            ("./usr/lib/data", b'0', 0o600, 0, 0),
            ("./", b'5', 0o755, 1000, 0),
            ("./", b'5', 0o755, 0, 1000),
        ] {
            let mut member = header(name, 0, kind);
            member[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
            member[108..115].copy_from_slice(format!("{uid:07o}").as_bytes());
            member[116..123].copy_from_slice(format!("{gid:07o}").as_bytes());
            checksum(&mut member);
            member.extend(header("./file", 1, b'0'));
            payload(&mut member, b"x");
            member.extend(vec![0u8; BLOCK * 2]);
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), &member).unwrap();
            let error = payload_file_digests(file.path()).await.unwrap_err();
            assert!(
                error.to_string().contains("permissions")
                    || error.to_string().contains("ownership"),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn includes_root_and_public_file_metadata_for_readback() {
        let mut archive = header("./", 0, b'5');
        archive.extend(header("./usr/", 0, b'5'));
        archive.extend(header("./usr/file", 1, b'0'));
        payload(&mut archive, b"x");
        archive.extend(vec![0u8; BLOCK * 2]);
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), archive).unwrap();
        let manifest = payload_manifest(file.path()).await.unwrap();
        assert_eq!(manifest.permissions, "644 f usr/file\n755 d .\n755 d usr\n");
        assert_eq!(manifest.digests.lines().count(), 1);
    }

    #[test]
    fn android_storage_results_name_their_reason() {
        use crate::executor::{android_storage_outcome, AndroidStorage};
        for (marker, expected) in [
            ("RMINSTALLER_STORAGE_ABSENT", AndroidStorage::Absent),
            ("RMINSTALLER_STORAGE_KEPT", AndroidStorage::Kept),
            ("RMINSTALLER_STORAGE_REPAIRED", AndroidStorage::Repaired),
            ("RMINSTALLER_STORAGE_REMOVED", AndroidStorage::Removed),
            ("RMINSTALLER_STORAGE_CREATED", AndroidStorage::Created),
        ] {
            let stdout =
                format!("RMINSTALLER_STORAGE_FSCK check=0 repair=none verify=none\n{marker}\n");
            assert_eq!(android_storage_outcome(0, &stdout).unwrap(), expected);
            // A marker is only believed together with a successful status.
            assert!(android_storage_outcome(82, &stdout).is_err());
        }
        assert!(android_storage_outcome(0, "").is_err());
        let reason = |status| android_storage_outcome(status, "").unwrap_err().to_string();
        assert!(reason(82).contains("is damaged and could not be repaired automatically"));
        assert!(reason(81).contains("is not a storage file this release can reuse"));
        assert!(reason(85).contains("is in use by a running Android system"));
        assert!(reason(86).contains("could not be checked; it was left unchanged"));
        // Damage and a check that could not run are never the same message:
        // only the first one may lead the user towards deleting app data.
        assert_ne!(reason(82), reason(86));
        for status in [80, 83, 84, 87, 1, 255] {
            assert!(!reason(status).contains("damaged"), "{status}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn remote_readback_rejects_changed_permissions_ownership_and_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("root");
        for relative in [
            "", "usr", "usr/bin", "usr/sbin", "usr/lib", "etc", "var", "var/lib",
        ] {
            let path = root.join(relative);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let file = root.join("usr/file");
        std::fs::write(&file, b"x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let manifest = temporary.path().join("permissions");
        std::fs::write(&manifest, "755 d .\n644 f usr/file\n").unwrap();
        // Exercise the actual tablet script and actual filesystem modes without
        // requiring root. Only the reported ownership is controlled by this test.
        let script = format!("{}\nstat() {{ value=$(command stat \"$@\") || return; printf '%s:%s:0\\n' \"${{value%%:*}}\" \"$TEST_UID\"; }}\nverify_payload_permissions \"$1\" \"$2\"",
            rm_android_installer_core::remote::VERIFY_PAYLOAD_PERMISSIONS_SCRIPT);
        let check = |uid: &str| {
            std::process::Command::new("sh")
                .args(["-c", &script, "permission-test"])
                .arg(&root)
                .arg(&manifest)
                .env("TEST_UID", uid)
                .status()
                .unwrap()
                .success()
        };
        assert!(check("0"));
        assert!(!check("1000"));
        for path in [&root, &root.join("usr/sbin"), &file] {
            let original = path.metadata().unwrap().permissions();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(!check("0"));
            std::fs::set_permissions(path, original).unwrap();
        }
        std::fs::rename(&file, root.join("usr/real-file")).unwrap();
        symlink("real-file", &file).unwrap();
        assert!(!check("0"));
    }

    /// The archive reader is hand-written to keep the dependency set small.
    /// `sha256sum -c` on the tablet is only ever as good as the list
    /// this produces, so the awkward parts are pinned here: GNU long-name
    /// records, entries that are not regular files, and short-file padding.
    #[tokio::test]
    async fn reads_gnu_long_names_and_validates_safe_non_files() {
        let long = "usr/lib/modules/6.12.49+git+f21cbcc9ed9a/kernel/3rdparty/\
             nxp-iw61x-driver/drivers/net/wireless/nxp/iw61x/wlan_src/iw61x_mlan.ko";
        assert!(
            long.len() > 100,
            "the long name must not fit a ustar header"
        );

        let mut archive = Vec::new();
        archive.extend(header("./usr/", 0, b'5')); // directory: skipped
        archive.extend(header("./usr/bin/runc", 5, b'0'));
        payload(&mut archive, b"hello");
        archive.extend(header("././@LongLink", long.len() + 1, b'L'));
        payload(&mut archive, format!("{long}\0").as_bytes());
        archive.extend(header("./truncated-name", 3, b'0'));
        payload(&mut archive, b"abc");
        let mut link = header("./usr/lib/link", 0, b'2');
        link[157..166].copy_from_slice(b"../share\0");
        checksum(&mut link);
        archive.extend(link); // safe relative symlink: validated, not hashed
        archive.extend(vec![0u8; BLOCK * 2]);

        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &archive).unwrap();
        let manifest = payload_file_digests(file.path()).await.unwrap();

        // sha256 of "hello" and of "abc", against the paths the composition
        // will check on the tablet - the long name replacing the header's.
        assert_eq!(
            manifest,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824  usr/bin/runc\n\
             ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  \
             usr/lib/modules/6.12.49+git+f21cbcc9ed9a/kernel/3rdparty/\
             nxp-iw61x-driver/drivers/net/wireless/nxp/iw61x/wlan_src/iw61x_mlan.ko\n"
        );
    }

    #[tokio::test]
    async fn rejects_special_entries_and_escaping_symlinks() {
        for (kind, target) in [(b'1', "usr/bin/real"), (b'3', ""), (b'2', "/etc/passwd")] {
            let mut archive = Vec::new();
            let mut member = header("./usr/bin/link", 0, kind);
            member[157..157 + target.len()].copy_from_slice(target.as_bytes());
            checksum(&mut member);
            archive.extend(member);
            archive.extend(vec![0u8; BLOCK * 2]);
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), &archive).unwrap();
            assert!(payload_file_digests(file.path()).await.is_err());
        }
    }

    /// A member that would escape the root it is unpacked into must stop the
    /// install rather than merely go unverified.
    #[tokio::test]
    async fn refuses_a_path_that_escapes_the_root() {
        let mut archive = Vec::new();
        archive.extend(header("./../etc/passwd", 1, b'0'));
        payload(&mut archive, b"x");
        archive.extend(vec![0u8; BLOCK * 2]);

        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &archive).unwrap();
        let error = payload_file_digests(file.path()).await.unwrap_err();
        assert!(error.to_string().contains("unsafe path"), "{error}");
    }

    #[tokio::test]
    async fn rejects_bad_headers_and_a_symlink_replacing_a_prior_directory() {
        let mut bad_checksum = header("./usr/bin/tool", 1, b'0');
        bad_checksum[0] ^= 1;
        payload(&mut bad_checksum, b"x");
        bad_checksum.extend(vec![0u8; BLOCK * 2]);
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &bad_checksum).unwrap();
        let error = payload_file_digests(file.path()).await.unwrap_err();
        assert!(error.to_string().contains("checksum"), "{error}");

        let mut replaces_directory = Vec::new();
        replaces_directory.extend(header("./usr/bin/tool", 1, b'0'));
        payload(&mut replaces_directory, b"x");
        let mut link = header("./usr", 0, b'2');
        link[157..161].copy_from_slice(b"tmp\0");
        checksum(&mut link);
        replaces_directory.extend(link);
        replaces_directory.extend(vec![0u8; BLOCK * 2]);
        std::fs::write(file.path(), &replaces_directory).unwrap();
        let error = payload_file_digests(file.path()).await.unwrap_err();
        assert!(error.to_string().contains("prior directory"), "{error}");
    }

    /// Structural check against a real payload when the build tree has one.
    /// Deliberately not a pinned digest: the payload legitimately changes with
    /// every build, and a frozen hash would fail for that rather than for a
    /// reader defect.
    #[tokio::test]
    async fn real_payload_yields_a_usable_checksum_list() {
        let archive = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../payload/android13/remarkable-android-host-payload.tar");
        if !archive.exists() {
            eprintln!("skipping: no built payload in this tree");
            return;
        }
        let manifest = payload_file_digests(&archive).await.unwrap();
        let lines: Vec<&str> = manifest.lines().collect();
        assert!(lines.len() > 100, "a real payload has many files");
        assert!(lines.iter().all(|line| {
            let mut parts = line.splitn(2, "  ");
            let digest = parts.next().unwrap_or_default();
            let path = parts.next().unwrap_or_default();
            digest.len() == 64
                && digest
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase())
                && !path.is_empty()
                && !path.starts_with('/')
                && !path.starts_with("./")
        }));
        // The module tree has paths past 100 bytes; mishandling the GNU
        // long-name records would silently drop files from the check.
        assert!(lines
            .iter()
            .any(|line| line.contains("usr/lib/modules/") && line.len() > 120));
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(lines, sorted, "the list must be sorted for sha256sum -c");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_environment_is_shell_quoted_and_rejects_control_characters() {
        let values = std::collections::BTreeMap::from([
            (
                "RM_ANDROID_DEVICE_NAME".into(),
                "reMarkable Paper Pro".into(),
            ),
            ("RM_EXAMPLE".into(), "value; still data's".into()),
        ]);
        let rendered = render_device_env(&values).unwrap();
        assert!(rendered.contains("RM_ANDROID_DEVICE_NAME='reMarkable Paper Pro'\n"));
        assert!(rendered.contains("RM_EXAMPLE='value; still data'\\''s'\n"));

        assert!(render_device_env(&std::collections::BTreeMap::from([(
            "RM_BAD".into(),
            "first\nsecond".into(),
        )]))
        .is_err());
    }

    #[derive(Default)]
    struct UsageRecordingSink(std::sync::Mutex<Vec<crate::usage::UsageSignal>>);
    impl ProgressSink for UsageRecordingSink {
        fn on_step(&self, _: StepProgress) {}
        fn on_usage(&self, signal: crate::usage::UsageSignal) {
            self.0.lock().unwrap().push(signal);
        }
    }

    #[test]
    fn installation_usage_reports_one_observed_outcome_and_skips_non_install_actions() {
        use crate::usage::UsageSignal as S;
        for (started, completed, expected) in [
            (
                true,
                true,
                vec![S::InstallationStarted, S::InstallationSucceeded],
            ),
            (
                true,
                false,
                vec![S::InstallationStarted, S::InstallationFailed],
            ),
            (false, true, vec![]),
            (false, false, vec![]),
        ] {
            let sink = UsageRecordingSink::default();
            {
                let mut guard = InstallUsageGuard::new(&sink, started);
                if completed {
                    guard.complete();
                }
            }
            assert_eq!(*sink.0.lock().unwrap(), expected);
        }
    }

    struct QuietSink;

    impl ProgressSink for QuietSink {
        fn on_step(&self, _progress: StepProgress) {}
    }

    #[derive(Default)]
    struct RecordingSink(std::sync::Mutex<Vec<StepProgress>>);

    impl ProgressSink for RecordingSink {
        fn on_step(&self, progress: StepProgress) {
            self.0.lock().unwrap().push(progress);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_steps_report_activity_without_inventing_progress_or_outliving_the_step() {
        for fail in [false, true] {
            let sink = RecordingSink::default();
            let reporter = Reporter {
                sink: &sink,
                index: 0,
                total: 1,
                title: "Prepare a safe restart".into(),
                completed_work: 0,
                step_work: 1,
                total_work: 1,
                progress_floor: std::sync::Mutex::new(0.0),
                latest: std::sync::Mutex::new(None),
            };
            reporter.running("Waiting for the updater to stop".into(), Some(0.25));
            let result = reporter
                .with_activity(
                    async {
                        tokio::time::sleep(Duration::from_secs(6)).await;
                        if fail {
                            Err("device refused")
                        } else {
                            Ok(())
                        }
                    },
                    Duration::from_secs(2),
                )
                .await;
            assert_eq!(result.is_err(), fail);
            let events = sink.0.lock().unwrap().clone();
            assert_eq!(events.len(), 3);
            assert!(events[1].detail.ends_with("waiting 2s"));
            assert!(events[2].detail.ends_with("waiting 4s"));
            assert!(events.iter().all(|event| event.state == "running"
                && event.fraction == Some(0.25)
                && event.overall_fraction == 0.25
                && event.completed_steps == 0));
            tokio::time::advance(Duration::from_secs(20)).await;
            tokio::task::yield_now().await;
            assert_eq!(
                sink.0.lock().unwrap().len(),
                3,
                "no timer may escape a completed or failed step"
            );
        }
    }

    #[test]
    fn transfer_rate_is_measured_over_time_and_retry_backoff_is_bounded() {
        let started = Instant::now();
        let mut rate = DownloadRate::new(started);
        assert_eq!(
            rate.observe(started + Duration::from_millis(250), 250_000),
            None
        );
        assert_eq!(
            rate.observe(started + Duration::from_secs(1), 750_000),
            Some(1_000_000)
        );

        let policy = DownloadRetryPolicy {
            initial: Duration::from_secs(1),
            maximum: Duration::from_secs(5),
        };
        assert_eq!(policy.delay(1), Duration::from_secs(1));
        assert_eq!(policy.delay(2), Duration::from_secs(2));
        assert_eq!(policy.delay(3), Duration::from_secs(4));
        assert_eq!(policy.delay(20), Duration::from_secs(5));
    }

    #[test]
    fn resume_ranges_must_match_the_signed_file_geometry() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_RANGE,
            reqwest::header::HeaderValue::from_static("bytes 400-999/1000"),
        );
        assert_eq!(content_range_length(&headers, 400, 1000).unwrap(), 600);
        assert!(content_range_length(&headers, 399, 1000).is_err());
        assert!(content_range_length(&headers, 400, 999).is_err());
    }

    #[test]
    fn progress_weights_known_byte_passes_and_never_moves_backwards() {
        let image_bytes = 4 * 1024 * 1024 * 1024;
        let plan = core::Plan {
            kind: core::PlanKind::Install,
            stock_update: None,
            steps: vec![
                core::Step::Download {
                    artifact: "root".into(),
                    url: "https://example.invalid/root".into(),
                    sha256: "0".repeat(64),
                    size_bytes: image_bytes,
                    local_path: None,
                },
                core::Step::BackupSlot {
                    slot: core::Slot::A,
                    partition: "/dev/mmcblk0p2".into(),
                    size_bytes: image_bytes,
                },
            ],
            confirmation: "test".into(),
            summary: "test".into(),
        };
        let weights = plan_step_work(&plan);
        assert_eq!(weights[0], image_bytes * 2);
        assert_eq!(weights[1], image_bytes);

        let sink = RecordingSink::default();
        let reporter = Reporter {
            sink: &sink,
            index: 1,
            total: 2,
            title: "backup".into(),
            completed_work: weights[0],
            step_work: weights[1],
            total_work: weights.iter().sum(),
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        reporter.running("first phase".into(), Some(0.8));
        reporter.running("late lower report".into(), Some(0.2));
        reporter.running("unmeasurable verification".into(), None);
        reporter.done("complete".into());

        let events = sink.0.lock().unwrap();
        assert!(events
            .windows(2)
            .all(|pair| { pair[0].overall_fraction <= pair[1].overall_fraction }));
        assert_eq!(events[1].fraction, Some(0.8));
        assert_eq!(events[2].fraction, None);
        assert_eq!(events.last().unwrap().overall_fraction, 1.0);
        assert_eq!(events.last().unwrap().completed_steps, 2);
    }

    #[tokio::test]
    async fn a_cancelled_desktop_plan_stops_before_any_work() {
        let temp = tempfile::tempdir().unwrap();
        let cancellation = CancellationFlag::default();
        cancellation.cancel();
        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: Some(cancellation),
        };
        let facts = recovery_facts();
        let plan = core::Plan {
            kind: core::PlanKind::BootAndroid,
            stock_update: None,
            steps: Vec::new(),
            confirmation: "test".into(),
            summary: "test".into(),
        };
        let mut device = ScriptedDevice::default();
        let error = executor
            .run(
                &QuietSink,
                &mut device,
                &plan,
                &facts,
                &plan.confirmation,
                core::WRITE_RISK_ACKNOWLEDGEMENT,
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("installer window was closed"));
        assert!(device.write_partitions.is_empty());
    }

    #[derive(Default)]
    struct ScriptedDevice {
        installed_output: Option<String>,
        installed_status: u32,
        commands: Vec<String>,
        remote_files: Vec<(String, Vec<u8>)>,
        cleanup_output: Option<String>,
        cleanup_calls: usize,
        inventory: String,
        stale_until_reconnect: bool,
        fail_write: bool,
        fail_hash: bool,
        reboot_marker: bool,
        reconnects: usize,
        backup_bytes: Vec<u8>,
        written: Vec<u8>,
        write_partitions: Vec<String>,
    }

    #[async_trait::async_trait]
    impl DeviceTransport for ScriptedDevice {
        async fn exec(&mut self, command: &str) -> Result<crate::device::Output> {
            self.commands.push(command.to_string());
            if command.contains("RMINSTALLER_ANDROID_INSTALL_VERIFIED") {
                return Ok(crate::device::Output {
                    status: self.installed_status,
                    stdout: self.installed_output.clone().unwrap_or_default(),
                    stderr: String::new(),
                });
            }
            if command.contains("RMINSTALLER_RUNTIME_REMOVED") {
                self.cleanup_calls += 1;
                return Ok(crate::device::Output {
                    status: 0,
                    stdout: self.cleanup_output.clone().unwrap_or_default(),
                    stderr: String::new(),
                });
            }
            if self.stale_until_reconnect {
                bail!("Channel send error");
            }
            let stdout = if command == core::INVENTORY_SCRIPT {
                self.inventory.clone()
            } else if self.reboot_marker && command.contains("reboot") {
                format!("{}\n", core::remote::REBOOT_QUEUED_MARKER)
            } else {
                String::new()
            };
            Ok(crate::device::Output {
                status: 0,
                stdout,
                stderr: String::new(),
            })
        }

        async fn write_block_device(
            &mut self,
            partition: &str,
            source: &std::path::Path,
            progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            if self.fail_write {
                bail!("scripted disconnect during root restore");
            }
            self.written = tokio::fs::read(source).await?;
            self.write_partitions.push(partition.to_string());
            progress(self.written.len() as u64, self.written.len() as u64);
            Ok(self.written.len() as u64)
        }

        async fn clone_block_device(
            &mut self,
            _source_partition: &str,
            target_partition: &str,
            byte_count: u64,
            progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<()> {
            if self.fail_write {
                bail!("scripted disconnect during root clone");
            }
            self.written = b"scripted-clone".to_vec();
            self.write_partitions.push(target_partition.to_string());
            progress(byte_count, byte_count);
            Ok(())
        }

        async fn hash_block_device(
            &mut self,
            _partition: &str,
            byte_count: u64,
            progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<String> {
            if self.fail_hash {
                bail!("scripted read-back failure");
            }
            progress(byte_count, byte_count);
            Ok(crate::digest::sha256_bytes(&self.written))
        }

        async fn read_block_device(
            &mut self,
            _partition: &str,
            byte_count: u64,
            destination: &std::path::Path,
            progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<String> {
            if self.backup_bytes.is_empty() {
                bail!("unexpected backup read in scripted recovery");
            }
            if self.backup_bytes.len() as u64 != byte_count {
                bail!("scripted backup size mismatch");
            }
            tokio::fs::write(destination, &self.backup_bytes).await?;
            progress(byte_count, byte_count);
            Ok(crate::digest::sha256_bytes(&self.backup_bytes))
        }

        async fn remote_file_sha256(&mut self, _path: &str) -> Result<Option<String>> {
            Ok(None)
        }

        async fn upload(
            &mut self,
            _source: &std::path::Path,
            _destination: &str,
            _mode: u32,
            _expected_sha256: &str,
            _progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<()> {
            Ok(())
        }

        async fn write_remote_file(
            &mut self,
            destination: &str,
            contents: &[u8],
            _mode: u32,
        ) -> Result<()> {
            self.remote_files
                .push((destination.to_string(), contents.to_vec()));
            Ok(())
        }

        async fn prepare_reboot_access(&mut self) -> Result<()> {
            Ok(())
        }

        async fn clear_reboot_access(&mut self) -> Result<()> {
            Ok(())
        }

        async fn reconnect(&mut self) -> Result<()> {
            self.reconnects += 1;
            self.stale_until_reconnect = false;
            Ok(())
        }

        async fn disconnect(&mut self) {}
    }

    #[test]
    fn remote_writes_require_both_confirmation_and_responsibility_acknowledgement() {
        let write = RemoteOp::UploadFile {
            destination: "/home/root/test".into(),
            mode: 0o600,
        };
        assert!(authorize_remote_op(&write, "bound", "wrong", "", "upload").is_err());
        assert!(authorize_remote_op(&write, "bound", "bound", "", "upload").is_err());
        assert!(authorize_remote_op(
            &write,
            "bound",
            "bound",
            core::WRITE_RISK_ACKNOWLEDGEMENT,
            "upload",
        )
        .is_ok());
    }

    #[test]
    fn read_only_operations_do_not_require_write_acknowledgement() {
        let read = RemoteOp::ReadBlockDevice {
            partition: "/dev/mmcblk0p2".into(),
            byte_count: 4_294_967_296,
        };
        assert!(authorize_remote_op(&read, "bound", "", "", "backup").is_ok());
    }

    fn recovery_facts() -> core::DeviceFacts {
        serde_json::from_value(serde_json::json!({
            "model": "reMarkable Ferrari", "compatible": "fsl,imx8mm",
            "os_version": "3.28.0.164", "kernel_release": "kernel",
            "quill_library_sha256": "1".repeat(64), "root_source": "/dev/mmcblk0p3",
            "root_read_only": true, "mmc_device": "/dev/mmcblk0",
            "serial_hash": "2".repeat(64), "running_slot": "b", "selected_slot": "b",
            "root_a_errors": 0, "root_b_errors": 0, "swu_status": 0, "swu_applied": 0,
            "boot_flow": "regular", "secure_boot_unlocked": true, "battery_percent": 90,
            "battery_charging": false, "home_free_bytes": 20000000000u64,
            "root_a_bytes": 4u64, "root_b_bytes": 4u64,
            "root_a_mounted": false, "root_b_mounted": true,
            "updater_runtime_masked": true, "android_running": false,
            "inactive_android_present": false,
            "inactive_android_os_version": "",
            "inactive_android_quill_sha256": "",
            "inactive_android_runtime_channel": "",
            "inactive_android_release_id": "",
            "inactive_android_stock_slot": null,
            "inactive_android_slot": null,
            "auto_update_enabled": false, "xovi_autostart_present": false,
            "xovi_kill_switch": true, "runtime_commands": [], "lpgpr_dir": "/sys/devices/platform/lpgpr"
        }))
        .unwrap()
    }

    fn inventory_for(facts: &core::DeviceFacts) -> String {
        format!(
            "model={}\ncompatible={}\nos_version={}\nkernel_release={}\n\
             quill_library_sha256={}\nroot_source={}\nroot_read_only={}\nmmc_device={}\n\
             serial_hash={}\nrunning_slot={}\nselected_slot={}\nroot_a_errors={}\nroot_b_errors={}\n\
             swu_status={}\nswu_applied={}\nboot_flow={}\nsecure_boot={}\nbattery_percent={}\n\
             battery_status={}\nhome_free_bytes={}\nreusable_android_data_channel={}\n\
             reusable_android_data_bytes={}\nroot_a_bytes={}\nroot_b_bytes={}\n\
             root_a_mounted={}\nroot_b_mounted={}\nupdater_runtime_masked={}\nandroid_present={}\n\
             inactive_android_present={}\ninactive_android_os_version={}\n\
             inactive_android_quill_sha256={}\ninactive_android_runtime_channel={}\n\
             inactive_android_release_id={}\n\
             inactive_android_stock_slot={}\ninactive_android_slot={}\n\
             auto_update_enabled={}\nxovi_autostart_present={}\nxovi_kill_switch={}\n\
             runtime_commands={}\nlpgpr_dir={}",
            facts.model,
            facts.compatible,
            facts.os_version,
            facts.kernel_release,
            facts.quill_library_sha256,
            facts.root_source,
            if facts.root_read_only { "yes" } else { "no" },
            facts.mmc_device,
            facts.serial_hash,
            facts.running_slot.as_str(),
            facts.selected_slot.as_str(),
            facts.root_a_errors,
            facts.root_b_errors,
            facts.swu_status,
            facts.swu_applied,
            facts.boot_flow,
            if facts.secure_boot_unlocked { "unlocked" } else { "locked" },
            facts.battery_percent,
            if facts.battery_charging { "Charging" } else { "Discharging" },
            facts.home_free_bytes,
            facts.reusable_android_data_channel,
            facts.reusable_android_data_bytes,
            facts.root_a_bytes,
            facts.root_b_bytes,
            if facts.root_a_mounted { "yes" } else { "no" },
            if facts.root_b_mounted { "yes" } else { "no" },
            if facts.updater_runtime_masked { "yes" } else { "no" },
            if facts.android_running { "yes" } else { "no" },
            if facts.inactive_android_present { "yes" } else { "no" },
            facts.inactive_android_os_version,
            facts.inactive_android_quill_sha256,
            facts.inactive_android_runtime_channel,
            facts.inactive_android_release_id,
            facts
                .inactive_android_stock_slot
                .map(core::Slot::as_str)
                .unwrap_or(""),
            facts
                .inactive_android_slot
                .map(core::Slot::as_str)
                .unwrap_or(""),
            if facts.auto_update_enabled { "yes" } else { "no" },
            if facts.xovi_autostart_present { "yes" } else { "no" },
            if facts.xovi_kill_switch { "yes" } else { "no" },
            facts.runtime_commands.join(","),
            facts.lpgpr_dir,
        )
    }

    fn write_backup_set(path: &std::path::Path, facts: &core::DeviceFacts) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(
            path.join("inventory.json"),
            serde_json::to_vec_pretty(facts).unwrap(),
        )
        .unwrap();
        for (slot, bytes) in [("a", b"aaaa".as_slice()), ("b", b"bbbb".as_slice())] {
            let name = format!("root_{slot}.img");
            std::fs::write(path.join(&name), bytes).unwrap();
            let digest = crate::digest::sha256_bytes(bytes);
            std::fs::write(
                path.join(format!("{name}.sha256")),
                format!("{digest}  {name}\n"),
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn restore_accepts_one_bound_backup_and_rejects_corruption() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let facts = recovery_facts();
        write_backup_set(&primary, &facts);
        let selected = verify_restore_backup(&primary, &facts, core::Slot::A, 4)
            .await
            .unwrap();
        assert_eq!(
            selected.path,
            std::fs::canonicalize(primary.join("root_a.img")).unwrap()
        );
        assert_eq!(selected.sha256, crate::digest::sha256_bytes(b"aaaa"));

        std::fs::write(primary.join("root_a.img"), b"oops").unwrap();
        let error = match verify_restore_backup(&primary, &facts, core::Slot::A, 4).await {
            Ok(_) => panic!("a corrupted backup must be rejected"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("failed its checksum"));
    }

    #[tokio::test]
    async fn cleanup_checks_move_binding_and_requires_deletion_confirmation() {
        for (channel, delete, output, expected_ok, calls) in [
            (
                "android13",
                true,
                "RMINSTALLER_USERDATA_REMOVED\nRMINSTALLER_RUNTIME_REMOVED",
                false,
                0,
            ),
            ("android13-chiappa", true, "", false, 1),
            (
                "android13-chiappa",
                true,
                "RMINSTALLER_RUNTIME_REMOVED",
                false,
                1,
            ),
            (
                "android13-chiappa",
                true,
                "RMINSTALLER_USERDATA_REMOVED\nRMINSTALLER_RUNTIME_REMOVED",
                true,
                1,
            ),
            (
                "android13-chiappa",
                false,
                "RMINSTALLER_RUNTIME_REMOVED",
                true,
                1,
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut facts = recovery_facts();
            facts.model = "reMarkable Chiappa".into();
            facts.compatible = "fsl,imx93".into();
            facts.reusable_android_data_channel = "android13-chiappa".into();
            let executor = Executor {
                cache_dir: temp.path().join("cache"),
                backup_dir: temp.path().join("backup"),
                state_dir: temp.path().join("state"),
                diagnostics: None,
                cancellation: None,
            };
            let reporter = Reporter {
                sink: &QuietSink,
                index: 0,
                total: 1,
                title: "Remove Android".into(),
                completed_work: 0,
                step_work: 1,
                total_work: 1,
                progress_floor: std::sync::Mutex::new(0.0),
                latest: std::sync::Mutex::new(None),
            };
            let step = core::Step::RemoveAndroidRuntime {
                runtime_root: format!("/home/root/.local/share/remarkable-android/{channel}"),
                delete_user_data: delete,
            };
            let op = core::remote_op(&step, facts.running_slot, &facts.lpgpr_dir);
            let mut device = ScriptedDevice {
                cleanup_output: Some(output.into()),
                ..Default::default()
            };
            let result = executor
                .run_step(
                    &reporter,
                    &mut device,
                    &mut facts,
                    &step,
                    op,
                    &mut HashMap::new(),
                )
                .await;
            assert_eq!(result.is_ok(), expected_ok, "{result:?}");
            assert_eq!(device.cleanup_calls, calls);
        }
    }

    #[tokio::test]
    async fn offline_boot_verification_uses_no_cache_and_failure_stops_before_selection() {
        let profiles = core::embedded_boot_profiles().unwrap();
        let profile = &profiles.profiles[0];
        for (verified, status) in [(true, 0), (false, 0), (true, 1)] {
            let temp = tempfile::tempdir().unwrap();
            let (mut facts, _, executor, mut device) = recovery_fixture(&temp);
            facts.auto_update_enabled = true;
            let mut plan = core::boot_android_plan(&facts, profile);
            // Device geometry/rebind is covered by core and rebind tests.
            // Keep the real verification and selector ordering for the runner.
            plan.steps.retain(|s| {
                matches!(
                    s,
                    core::Step::VerifyInstalledAndroid { .. }
                        | core::Step::PrepareStock { .. }
                        | core::Step::BootAndroid { .. }
                )
            });
            device.installed_output =
                verified.then(|| "RMINSTALLER_ANDROID_INSTALL_VERIFIED".into());
            device.installed_status = status;
            if verified && status == 0 {
                let reporter = Reporter {
                    sink: &QuietSink,
                    index: 0,
                    total: 1,
                    title: "verify".into(),
                    completed_work: 0,
                    step_work: 1,
                    total_work: 1,
                    progress_floor: std::sync::Mutex::new(0.0),
                    latest: std::sync::Mutex::new(None),
                };
                let step = &plan.steps[0];
                let op = core::remote_op(step, facts.running_slot, &facts.lpgpr_dir);
                executor
                    .run_step(
                        &reporter,
                        &mut device,
                        &mut facts,
                        step,
                        op,
                        &mut HashMap::new(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    device.remote_files[0].1,
                    profile.payload_manifest.as_bytes()
                );
                assert_eq!(
                    device.remote_files[1].1,
                    profile.payload_permissions.as_bytes()
                );
                assert!(device
                    .remote_files
                    .iter()
                    .all(|(path, _)| path.starts_with("/tmp/")));
                assert!(!executor.cache_dir.exists());
            } else {
                let result = executor
                    .run_inhibited(
                        &QuietSink,
                        &mut device,
                        &plan,
                        &facts,
                        &plan.confirmation,
                        core::WRITE_RISK_ACKNOWLEDGEMENT,
                    )
                    .await;
                assert!(result.is_err());
                assert!(device
                    .commands
                    .iter()
                    .any(|c| c.contains("RMINSTALLER_ANDROID_INSTALL_VERIFIED")));
                assert!(!device
                    .commands
                    .iter()
                    .any(|c| c.contains(core::remote::REBOOT_QUEUED_MARKER)));
                assert!(
                    !device
                        .commands
                        .iter()
                        .any(|c| c.contains("RMPREPARE_STOCK_READY")),
                    "a failed signed Android audit must stop before stock policy changes"
                );
            }
            assert!(device.write_partitions.is_empty());
        }
    }

    fn recovery_fixture(
        temp: &tempfile::TempDir,
    ) -> (core::DeviceFacts, core::Plan, Executor, ScriptedDevice) {
        let facts = recovery_facts();
        let primary = temp.path().join("primary");
        write_backup_set(&primary, &facts);
        let mut plan = core::restore_plan(&facts, primary);
        // The production plan's rebind uses real 4 GiB root geometry. This
        // transport test deliberately uses four-byte fixtures, so exercise
        // rebind drift separately with production-sized facts below.
        plan.steps
            .retain(|step| !matches!(step, core::Step::Rebind { .. }));
        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let device = ScriptedDevice {
            inventory: inventory_for(&facts),
            ..Default::default()
        };
        (facts, plan, executor, device)
    }

    #[tokio::test]
    async fn scripted_restore_writes_only_the_inactive_root_and_resolves_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let (facts, plan, executor, mut device) = recovery_fixture(&temp);
        executor
            .run_inhibited(
                &QuietSink,
                &mut device,
                &plan,
                &facts,
                &plan.confirmation,
                core::WRITE_RISK_ACKNOWLEDGEMENT,
            )
            .await
            .unwrap();
        assert_eq!(device.written, b"aaaa");
        assert_eq!(
            device.write_partitions,
            vec![facts.target_slot().root_partition(&facts.mmc_device)]
        );
        let store = JournalStore::new(&executor.state_dir).unwrap();
        assert!(store
            .latest_pending(Some("222222222222"))
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn scripted_restore_failures_leave_a_recovery_journal_after_mutation_begins() {
        for failure in ["write", "readback"] {
            let temp = tempfile::tempdir().unwrap();
            let (facts, plan, executor, mut device) = recovery_fixture(&temp);
            device.fail_write = failure == "write";
            device.fail_hash = failure == "readback";
            assert!(executor
                .run_inhibited(
                    &QuietSink,
                    &mut device,
                    &plan,
                    &facts,
                    &plan.confirmation,
                    core::WRITE_RISK_ACKNOWLEDGEMENT,
                )
                .await
                .is_err());
            let pending = JournalStore::new(&executor.state_dir)
                .unwrap()
                .latest_pending(Some("222222222222"))
                .unwrap()
                .unwrap_or_else(|| panic!("{failure} did not leave recovery state"));
            assert_eq!(
                pending.primary_backup_set,
                Some(temp.path().join("primary"))
            );
        }
    }

    #[tokio::test]
    async fn staged_inputs_are_rechecked_against_the_plan_digest() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("boot-writers.sha256");
        tokio::fs::write(&source, b"reviewed").await.unwrap();
        let expected = crate::digest::sha256_bytes(b"reviewed");
        tokio::fs::write(&source, b"changed!").await.unwrap();

        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let reporter = Reporter {
            sink: &QuietSink,
            index: 0,
            total: 1,
            title: "stage".into(),
            completed_work: 0,
            step_work: 1,
            total_work: 1,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        let artifacts = HashMap::from([(
            "boot writers".into(),
            VerifiedArtifact {
                path: source,
                sha256: expected.clone(),
            },
        )]);
        let mut device = ScriptedDevice::default();
        let error = executor
            .stage_artifact(
                &reporter,
                &mut device,
                &artifacts,
                "boot writers",
                "/tmp/boot-writers",
                0o444,
                &expected,
                0.0,
                1.0,
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("changed after it was verified"));
    }

    #[tokio::test]
    async fn restore_uses_the_digest_bound_when_a_backup_was_verified() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("root-a.img");
        tokio::fs::write(&source, b"good").await.unwrap();
        let expected = crate::digest::sha256_bytes(b"good");
        let mut artifacts = HashMap::from([(
            "stock root a".into(),
            VerifiedArtifact {
                path: source.clone(),
                sha256: expected,
            },
        )]);
        // Changing the image after the backup check must
        // not redefine the in-memory digest the restore is bound to.
        tokio::fs::write(&source, b"evil").await.unwrap();

        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let reporter = Reporter {
            sink: &QuietSink,
            index: 0,
            total: 1,
            title: "restore".into(),
            completed_work: 0,
            step_work: 1,
            total_work: 1,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        let mut device = ScriptedDevice::default();
        let mut facts = recovery_facts();
        let error = executor
            .run_step(
                &reporter,
                &mut device,
                &mut facts,
                &core::Step::RestoreInactiveRoot {
                    slot: core::Slot::A,
                    source_slot: core::Slot::A,
                    partition: "/dev/mmcblk0p2".into(),
                    backup_artifact: "stock root a".into(),
                    size_bytes: 4,
                },
                RemoteOp::StreamToBlockDevice {
                    partition: "/dev/mmcblk0p2".into(),
                    expect_bytes: 4,
                },
                &mut artifacts,
            )
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("changed after it was checked"));
    }

    #[tokio::test]
    async fn selected_backup_folder_receives_the_verified_image() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: primary.clone(),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let reporter = Reporter {
            sink: &QuietSink,
            index: 0,
            total: 1,
            title: "backup".into(),
            completed_work: 0,
            step_work: 1,
            total_work: 1,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        let mut device = ScriptedDevice {
            backup_bytes: b"root".to_vec(),
            ..Default::default()
        };
        let mut facts = recovery_facts();
        let mut artifacts = HashMap::new();
        executor
            .run_step(
                &reporter,
                &mut device,
                &mut facts,
                &core::Step::BackupSlot {
                    slot: core::Slot::A,
                    partition: "/dev/mmcblk0p2".into(),
                    size_bytes: 4,
                },
                RemoteOp::ReadBlockDevice {
                    partition: "/dev/mmcblk0p2".into(),
                    byte_count: 4,
                },
                &mut artifacts,
            )
            .await
            .unwrap();
        assert!(primary.join("root_a.img").is_file());
        assert!(primary.join("root_a.img.sha256").is_file());
        assert!(primary.join("inventory.json").is_file());
        assert_eq!(
            artifacts.get("stock root a").unwrap().sha256,
            crate::digest::sha256_bytes(b"root")
        );
    }

    #[tokio::test]
    async fn a_hash_verified_shared_download_is_reused_without_network_access() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("downloads");
        tokio::fs::create_dir_all(&cache).await.unwrap();
        let payload = b"already downloaded and verified";
        let destination = cache.join("payload.bin");
        tokio::fs::write(&destination, payload).await.unwrap();
        let executor = Executor {
            cache_dir: cache,
            backup_dir: temp.path().join("backup"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let sink = UsageRecordingSink::default();
        let reporter = Reporter {
            sink: &sink,
            index: 0,
            total: 1,
            title: "download".into(),
            completed_work: 0,
            step_work: payload.len() as u64,
            total_work: payload.len() as u64,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };

        // This host is deliberately non-routable. Success therefore proves
        // the verified cache hit returned before constructing a network
        // request, while the production path still checked size and SHA-256.
        let reused = executor
            .download(
                &reporter,
                "https://downloads.example.invalid/payload.bin",
                &crate::digest::sha256_bytes(payload),
                payload.len() as u64,
            )
            .await
            .unwrap();
        assert_eq!(reused, destination);
        assert_eq!(tokio::fs::read(reused).await.unwrap(), payload);
        assert!(
            sink.0.lock().unwrap().is_empty(),
            "a cache hit is not a new download"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn download_cache_refuses_redirected_complete_and_partial_files() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("downloads");
        tokio::fs::create_dir_all(&cache).await.unwrap();
        let outside = temp.path().join("outside.bin");
        tokio::fs::write(&outside, b"outside must stay unchanged")
            .await
            .unwrap();
        let executor = Executor {
            cache_dir: cache.clone(),
            backup_dir: temp.path().join("backup"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let reporter = Reporter {
            sink: &QuietSink,
            index: 0,
            total: 1,
            title: "download".into(),
            completed_work: 0,
            step_work: 1,
            total_work: 1,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };

        symlink(&outside, cache.join("payload.bin")).unwrap();
        let error = executor
            .download(
                &reporter,
                "https://downloads.example.invalid/payload.bin",
                &crate::digest::sha256_bytes(b"payload"),
                7,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("non-redirected"), "{error:#}");
        tokio::fs::remove_file(cache.join("payload.bin"))
            .await
            .unwrap();

        symlink(&outside, cache.join("payload.bin.partial")).unwrap();
        let error = executor
            .download(
                &reporter,
                "https://downloads.example.invalid/payload.bin",
                &crate::digest::sha256_bytes(b"payload"),
                7,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("non-redirected"), "{error:#}");
        assert_eq!(
            tokio::fs::read(&outside).await.unwrap(),
            b"outside must stay unchanged"
        );
    }

    #[tokio::test]
    async fn a_compromised_host_cannot_replace_payload_and_checksum_sidecar() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let genuine = b"offline-signed genuine payload";
        let mut malicious = genuine.to_vec();
        malicious[0] ^= 0x20;
        // This is exactly the value an attacker would publish in a neighboring
        // `.sha256` file. The downloader has no input for it: only the digest
        // authenticated by the offline-signed catalog is passed below.
        let attacker_sidecar = crate::digest::sha256_bytes(&malicious);
        assert_ne!(attacker_sidecar, crate::digest::sha256_bytes(genuine));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        malicious.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            stream.write_all(&malicious).await.unwrap();
            stream.shutdown().await.unwrap();
        });

        let temporary = tempfile::tempdir().unwrap();
        let executor = Executor {
            cache_dir: temporary.path().join("downloads"),
            backup_dir: temporary.path().join("backup"),
            state_dir: temporary.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let reporter = Reporter {
            sink: &QuietSink,
            index: 0,
            total: 1,
            title: "download".into(),
            completed_work: 0,
            step_work: genuine.len() as u64 * 2,
            total_work: genuine.len() as u64 * 2,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        let client = reqwest::Client::builder().build().unwrap();
        let error = executor
            .download_with_client(
                &reporter,
                &format!("http://{address}/payload.bin"),
                &crate::digest::sha256_bytes(genuine),
                genuine.len() as u64,
                &client,
                DownloadTransport {
                    retry: DownloadRetryPolicy::default(),
                },
            )
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(format!("{error:#}").contains("tampered"), "{error:#}");
        assert!(!temporary.path().join("downloads/payload.bin").exists());
        assert!(!temporary
            .path()
            .join("downloads/payload.bin.partial")
            .exists());
    }

    #[tokio::test]
    async fn an_interrupted_download_reconnects_resumes_and_reports_speed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn request_text(stream: &mut tokio::net::TcpStream) -> String {
            let mut bytes = Vec::new();
            let mut block = [0_u8; 2048];
            loop {
                let read = stream.read(&mut block).await.unwrap();
                assert!(read > 0, "client closed before completing its request");
                bytes.extend_from_slice(&block[..read]);
                if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
                assert!(
                    bytes.len() < 32 * 1024,
                    "test request headers are unbounded"
                );
            }
            String::from_utf8(bytes).unwrap()
        }

        let payload = vec![0x5a_u8; 1_200_000];
        let cutoff = 350_000_usize;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served_payload = payload.clone();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let first_request = request_text(&mut first).await;
            assert!(!first_request
                .to_ascii_lowercase()
                .contains("\r\nauthorization:"));
            assert!(!first_request
                .to_ascii_lowercase()
                .contains("\r\nx-rm-access-"));
            assert!(
                !first_request.to_ascii_lowercase().contains("\r\nrange:"),
                "the initial request must start at byte zero"
            );
            first
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\n",
                        served_payload.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            first.write_all(&served_payload[..cutoff]).await.unwrap();
            first.shutdown().await.unwrap();

            let (mut second, _) = listener.accept().await.unwrap();
            let second_request = request_text(&mut second).await;
            assert!(!second_request
                .to_ascii_lowercase()
                .contains("\r\nauthorization:"));
            assert!(!second_request
                .to_ascii_lowercase()
                .contains("\r\nx-rm-access-"));
            let requested_offset = second_request
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("range: bytes=")
                        .and_then(|range| range.strip_suffix('-'))
                        .and_then(|offset| offset.parse::<usize>().ok())
                })
                .expect("the reconnect must use a byte-range request");
            assert_eq!(requested_offset, cutoff);
            assert!(
                second_request
                    .to_ascii_lowercase()
                    .contains("\r\nif-range: \"fixture-v1\""),
                "the reconnect must bind its range to the first response"
            );
            second
                .write_all(
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\n",
                        served_payload.len() - requested_offset,
                        requested_offset,
                        served_payload.len() - 1,
                        served_payload.len(),
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            for chunk in served_payload[requested_offset..].chunks(64 * 1024) {
                second.write_all(chunk).await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            second.shutdown().await.unwrap();
            requested_offset
        });

        let temp = tempfile::tempdir().unwrap();
        let executor = Executor {
            cache_dir: temp.path().join("downloads"),
            backup_dir: temp.path().join("backup"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let sink = RecordingSink::default();
        let reporter = Reporter {
            sink: &sink,
            index: 0,
            total: 1,
            title: "download".into(),
            completed_work: 0,
            step_work: payload.len() as u64 * 2,
            total_work: payload.len() as u64 * 2,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        let client = reqwest::Client::builder().build().unwrap();
        let url = format!("http://{address}/payload.bin");
        let downloaded = executor
            .download_with_client(
                &reporter,
                &url,
                &crate::digest::sha256_bytes(&payload),
                payload.len() as u64,
                &client,
                DownloadTransport {
                    retry: DownloadRetryPolicy {
                        initial: Duration::from_millis(5),
                        maximum: Duration::from_millis(5),
                    },
                },
            )
            .await
            .unwrap();
        assert_eq!(server.await.unwrap(), cutoff);
        assert_eq!(tokio::fs::read(downloaded).await.unwrap(), payload);

        let events = sink.0.lock().unwrap();
        assert!(events.iter().any(|event| event.bytes_per_second == Some(0)));
        assert!(events
            .iter()
            .any(|event| event.bytes_per_second.is_some_and(|rate| rate > 0)));
        assert!(events
            .iter()
            .any(|event| event.detail.contains("retrying automatically")));
    }

    #[tokio::test]
    async fn rebind_drift_stops_before_a_root_is_written() {
        let temp = tempfile::tempdir().unwrap();
        let mut facts = recovery_facts();
        facts.root_a_bytes = 4_294_967_296;
        facts.root_b_bytes = 4_294_967_296;
        let plan = core::Plan {
            kind: core::PlanKind::Restore,
            stock_update: None,
            steps: vec![core::Step::Rebind {
                expected: Box::new(facts.clone()),
                requirements: core::RebindRequirements {
                    required_home_bytes: 0,
                    prepared_stock: false,
                },
            }],
            confirmation: "test-confirmation".into(),
            summary: "test".into(),
        };
        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let mut device = ScriptedDevice {
            inventory: inventory_for(&facts),
            ..Default::default()
        };
        device.inventory = device
            .inventory
            .replace("selected_slot=b", "selected_slot=a");
        let error = executor
            .run_inhibited(
                &QuietSink,
                &mut device,
                &plan,
                &facts,
                &plan.confirmation,
                core::WRITE_RISK_ACKNOWLEDGEMENT,
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("safety-critical state changed"),
            "{error:#}"
        );
        assert_eq!(device.reconnects, 1);
        assert!(device.written.is_empty());
        assert!(JournalStore::new(&executor.state_dir)
            .unwrap()
            .latest_pending(Some("222222222222"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn rebind_accepts_only_the_exact_android_identity_expected_for_the_stage() {
        let mut expected = recovery_facts();
        expected.root_a_bytes = 4_294_967_296;
        expected.root_b_bytes = 4_294_967_296;
        expected.inactive_android_present = true;
        expected.inactive_android_os_version = "3.27.3.0".into();
        expected.inactive_android_quill_sha256 = "3".repeat(64);
        expected.inactive_android_runtime_channel = "android13".into();
        expected.inactive_android_release_id = "android13-rqmi-public-test-2026-08".into();
        expected.inactive_android_stock_slot = Some(core::Slot::B);
        expected.inactive_android_slot = Some(core::Slot::A);
        expected.inactive_android_device_family = "ferrari".into();
        let requirements = core::RebindRequirements {
            required_home_bytes: 0,
            prepared_stock: true,
        };

        validate_rebind(&expected, &expected, &requirements)
            .expect("the exact post-compose identity must pass the final safety gate");

        let mut wrong_release = expected.clone();
        wrong_release.inactive_android_release_id = "unexpected-release".into();
        let error = validate_rebind(&expected, &wrong_release, &requirements).unwrap_err();
        assert!(
            format!("{error:#}").contains("inactive_android_release_id"),
            "{error:#}"
        );

        let mut wrong_family = expected.clone();
        wrong_family.inactive_android_device_family = "chiappa".into();
        let error = validate_rebind(&expected, &wrong_family, &requirements).unwrap_err();
        assert!(
            format!("{error:#}").contains("inactive_android_device_family"),
            "{error:#}"
        );
    }

    #[test]
    fn recovery_rebind_accepts_the_fresh_post_failure_snapshot() {
        let mut fresh = recovery_facts();
        fresh.root_a_bytes = 4_294_967_296;
        fresh.root_b_bytes = 4_294_967_296;
        fresh.inactive_android_present = true;
        fresh.inactive_android_os_version = "3.27.3.0".into();
        fresh.inactive_android_quill_sha256 = "3".repeat(64);
        fresh.inactive_android_runtime_channel = "android13".into();
        fresh.inactive_android_release_id = "android13-rqmi-public-test-2026-08".into();
        fresh.inactive_android_stock_slot = Some(core::Slot::B);
        fresh.inactive_android_slot = Some(core::Slot::A);
        fresh.inactive_android_device_family = "ferrari".into();
        fresh.reusable_android_data_channel = "android13".into();
        fresh.reusable_android_data_bytes = 8_589_934_592;
        let requirements = core::RebindRequirements {
            required_home_bytes: 0,
            prepared_stock: false,
        };

        validate_rebind(&fresh, &fresh, &requirements)
            .expect("recovery must accept the fresh state it was reviewed against");

        let mut stale_preflight = fresh.clone();
        stale_preflight.inactive_android_present = false;
        stale_preflight.inactive_android_os_version.clear();
        stale_preflight.inactive_android_quill_sha256.clear();
        stale_preflight.inactive_android_runtime_channel.clear();
        stale_preflight.inactive_android_release_id.clear();
        stale_preflight.inactive_android_stock_slot = None;
        stale_preflight.inactive_android_slot = None;
        stale_preflight.inactive_android_device_family.clear();
        stale_preflight.reusable_android_data_channel.clear();
        stale_preflight.reusable_android_data_bytes = 0;
        let error = validate_rebind(&stale_preflight, &fresh, &requirements).unwrap_err();
        let detail = format!("{error:#}");
        assert!(detail.contains("inactive_android_present"), "{detail}");
        assert!(detail.contains("reusable_android_data_bytes"), "{detail}");
    }

    #[tokio::test]
    async fn rebind_replaces_an_idle_ssh_session_before_inventory() {
        let temp = tempfile::tempdir().unwrap();
        let mut facts = recovery_facts();
        facts.root_a_bytes = 4_294_967_296;
        facts.root_b_bytes = 4_294_967_296;
        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let reporter = Reporter {
            sink: &QuietSink,
            index: 0,
            total: 1,
            title: "Re-check the tablet and safety gates".into(),
            completed_work: 0,
            step_work: 1,
            total_work: 1,
            progress_floor: std::sync::Mutex::new(0.0),
            latest: std::sync::Mutex::new(None),
        };
        let mut device = ScriptedDevice {
            inventory: inventory_for(&facts),
            stale_until_reconnect: true,
            ..Default::default()
        };
        let mut current = facts.clone();
        let step = core::Step::Rebind {
            expected: Box::new(facts),
            requirements: core::RebindRequirements {
                required_home_bytes: 0,
                prepared_stock: false,
            },
        };
        let op = remote_op(&step, current.running_slot, &current.lpgpr_dir);
        let detail = executor
            .run_step(
                &reporter,
                &mut device,
                &mut current,
                &step,
                op,
                &mut HashMap::new(),
            )
            .await
            .unwrap();

        assert_eq!(detail, "same tablet; all safety gates still hold");
        assert_eq!(device.reconnects, 1);
        assert!(device.write_partitions.is_empty());
    }

    #[tokio::test]
    async fn missing_reboot_marker_fails_without_waiting_or_claiming_success() {
        let temp = tempfile::tempdir().unwrap();
        let facts = recovery_facts();
        let plan = core::Plan {
            kind: core::PlanKind::UpdateStock,
            stock_update: None,
            steps: vec![core::Step::BootAndroid {
                device_family: "ferrari".into(),
                mmc_device: facts.mmc_device.clone(),
                stock_slot: facts.running_slot,
                android_slot: facts.target_slot(),
                slotctl_sha256: "a".repeat(64),
                timeout_s: 1,
            }],
            confirmation: "test-confirmation".into(),
            summary: "test".into(),
        };
        let executor = Executor {
            cache_dir: temp.path().join("cache"),
            backup_dir: temp.path().join("backups"),
            state_dir: temp.path().join("state"),
            diagnostics: None,
            cancellation: None,
        };
        let mut device = ScriptedDevice {
            inventory: inventory_for(&facts),
            ..Default::default()
        };
        let error = executor
            .run_inhibited(
                &QuietSink,
                &mut device,
                &plan,
                &facts,
                &plan.confirmation,
                core::WRITE_RISK_ACKNOWLEDGEMENT,
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("did not prove reboot was queued"),
            "{error:#}"
        );
    }
}
