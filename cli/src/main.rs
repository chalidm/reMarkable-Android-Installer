// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Command-line shell over the installer runtime.
//!
//! Same posture as `deployment/rmdeploy.py`: read-only by default, every
//! destructive run behind `--execute --confirm '<exact token>'`, and the token
//! is bound to one physical tablet and one slot. Arguments are parsed by hand,
//! like the host daemons, so the whole surface stays readable in one file.

use anyhow::{anyhow, bail, Context, Result};
use rm_android_installer_core as core;
use rm_android_installer_runtime::usage::{UsageClient, UsageOperation, UsageSignal};
use rm_android_installer_runtime::{
    download_https_text, verify_live_test_artifact, Auth, CatalogTrustStore, Device, DiagnosticLog,
    Executor, HostKeyTrustStore, InstallationWorkspace, JournalStore, ProgressSink, StepProgress,
    DEFAULT_HOST,
};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const USAGE: &str = "\
usage: rm-android-cli <verb> [options]

verbs
  check         read the tablet and print every preflight check
  install       plan (default) or perform an Android install
  boot-android  verify and boot an existing Android installation (no reinstall)
  update-stock  plan (default) or prepare the tablet to take a stock update
  restore       restore the inactive root exactly from its original backup
  uninstall     seed current stock and remove Android (app data kept by default)

options
  --host ADDR            tablet address            (default 10.11.99.1)
  --allow-custom-host    explicitly permit --host outside the direct USB address
  --trust-new-host-key   forget the prior tablet SSH identity before connecting
  --password-env VAR     read the SSH password from this environment variable
  --password-file PATH   read the SSH password from the first line of a file
  --identity PATH        authenticate with an Ed25519/ECDSA private key instead
  --manifest PATH|URL    release index             (default: the published index)
  --release ID           pick a release explicitly (default: the matching one)
  --cache-dir DIR        downloaded artifacts for non-install actions
  --backup-dir DIR       required install backup folder
  --backup-set DIR       backup folder to use for exact restore
  --delete-android-data  with uninstall, permanently delete Android app data;
                         with install, delete app data left by an earlier
                         installation instead of repairing and keeping it
  --state-dir DIR        recovery journals         (default ./installer-state)
  --log-dir DIR          diagnostic logs for non-install actions
  --acknowledge-risk     accept the device risks and included usage counts
  --acknowledge-device-writes
                         accept full responsibility for device-changing work
  --execute              actually perform the plan
  --confirm TOKEN        the exact token the dry run printed

The password is shown on the tablet under
Settings > General > Help > Copyrights and licenses.";

const MAX_RELEASE_INDEX_BYTES: usize = 2 * 1024 * 1024;

fn build_identity() -> &'static str {
    option_env!("RM_INSTALLER_BUILD_ID").unwrap_or("source-build-unidentified")
}

fn distribution_mode() -> core::DistributionMode {
    core::installer_build_config().distribution_mode
}

struct Options {
    verb: String,
    host: String,
    allow_custom_host: bool,
    trust_new_host_key: bool,
    auth: Option<Auth>,
    manifest: String,
    release: Option<String>,
    cache_dir: PathBuf,
    cache_dir_explicit: bool,
    backup_dir: Option<PathBuf>,
    backup_set: Option<PathBuf>,
    delete_android_data: bool,
    state_dir: PathBuf,
    log_dir: PathBuf,
    log_dir_explicit: bool,
    acknowledge_risk: bool,
    acknowledge_device_writes: bool,
    execute: bool,
    confirm: String,
}

fn early_log_dir(arguments: &[String]) -> PathBuf {
    let mut directory = PathBuf::from("installer-logs");
    let mut index = 2;
    while index < arguments.len() {
        if arguments[index] == "--log-dir" {
            if let Some(value) = arguments.get(index + 1).filter(|value| !value.is_empty()) {
                directory = PathBuf::from(value);
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    directory
}

fn register_argument_redactions(diagnostics: &DiagnosticLog, arguments: &[String]) {
    let mut index = 2;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        let takes_value = matches!(
            option,
            "--host"
                | "--password-env"
                | "--password-file"
                | "--identity"
                | "--manifest"
                | "--release"
                | "--cache-dir"
                | "--backup-dir"
                | "--backup-set"
                | "--state-dir"
                | "--log-dir"
                | "--confirm"
        );
        if let Some(value) = takes_value.then(|| arguments.get(index + 1)).flatten() {
            match option {
                "--host" => diagnostics.add_redaction(value.trim(), "<tablet-address>"),
                "--manifest" if value.starts_with("https://") => {
                    diagnostics.add_redaction(value, "<release-index-url>")
                }
                "--manifest" => diagnostics
                    .add_path_redaction(std::path::Path::new(value), "<local-release-index>"),
                "--password-file" => {
                    diagnostics.add_path_redaction(std::path::Path::new(value), "<password-file>")
                }
                "--identity" => {
                    diagnostics.add_path_redaction(std::path::Path::new(value), "<ssh-private-key>")
                }
                "--cache-dir" | "--backup-dir" | "--backup-set" | "--state-dir" | "--log-dir" => {
                    diagnostics.add_path_redaction(
                        std::path::Path::new(value),
                        "<user-selected-directory>",
                    )
                }
                _ => {}
            }
        }
        index += if takes_value { 2 } else { 1 };
    }
}

fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Options> {
    let mut arguments = arguments.into_iter();
    arguments.next();
    let verb = arguments.next().ok_or_else(|| anyhow!(USAGE))?;
    if !matches!(
        verb.as_str(),
        "check" | "install" | "boot-android" | "update-stock" | "restore" | "uninstall"
    ) {
        bail!(USAGE);
    }
    let mut options = Options {
        verb,
        host: "10.11.99.1".into(),
        allow_custom_host: false,
        trust_new_host_key: false,
        auth: None,
        manifest: core::installer_build_config().release_index_url.clone(),
        release: None,
        cache_dir: PathBuf::from("installer-cache"),
        cache_dir_explicit: false,
        backup_dir: None,
        backup_set: None,
        delete_android_data: false,
        state_dir: PathBuf::from("installer-state"),
        log_dir: PathBuf::from("installer-logs"),
        log_dir_explicit: false,
        acknowledge_risk: false,
        acknowledge_device_writes: false,
        execute: false,
        confirm: String::new(),
    };
    while let Some(argument) = arguments.next() {
        let mut value = || {
            arguments
                .next()
                .ok_or_else(|| anyhow!("{argument} needs a value"))
        };
        match argument.as_str() {
            "--host" => options.host = value()?,
            "--allow-custom-host" => options.allow_custom_host = true,
            "--trust-new-host-key" => options.trust_new_host_key = true,
            "--password-env" => {
                if options.auth.is_some() {
                    bail!("choose exactly one authentication option");
                }
                let variable = value()?;
                let password = std::env::var(&variable)
                    .with_context(|| format!("environment variable {variable} is not set"))?;
                if password.is_empty() {
                    bail!("environment variable {variable} contains an empty password");
                }
                options.auth = Some(Auth::password(password));
            }
            "--password-file" => {
                if options.auth.is_some() {
                    bail!("choose exactly one authentication option");
                }
                let path = value()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if std::fs::metadata(&path)
                        .with_context(|| format!("cannot inspect {path}"))?
                        .permissions()
                        .mode()
                        & 0o077
                        != 0
                    {
                        bail!(
                            "password file {path} is readable by other users; run chmod 600 on it"
                        );
                    }
                }
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("cannot read {path}"))?;
                let password = text.lines().next().unwrap_or("").to_string();
                if password.is_empty() {
                    bail!("password file {path} has an empty first line");
                }
                options.auth = Some(Auth::password(password));
            }
            "--identity" => {
                if options.auth.is_some() {
                    bail!("choose exactly one authentication option");
                }
                options.auth = Some(Auth::KeyFile(PathBuf::from(value()?)));
            }
            "--manifest" => options.manifest = value()?,
            "--release" => options.release = Some(value()?),
            "--cache-dir" => {
                options.cache_dir = PathBuf::from(value()?);
                options.cache_dir_explicit = true;
            }
            "--backup-dir" => options.backup_dir = Some(PathBuf::from(value()?)),
            "--backup-set" => options.backup_set = Some(PathBuf::from(value()?)),
            "--delete-android-data" => options.delete_android_data = true,
            "--state-dir" => options.state_dir = PathBuf::from(value()?),
            "--log-dir" => {
                options.log_dir = PathBuf::from(value()?);
                options.log_dir_explicit = true;
            }
            "--acknowledge-risk" => options.acknowledge_risk = true,
            "--acknowledge-device-writes" => options.acknowledge_device_writes = true,
            "--execute" => options.execute = true,
            "--confirm" => options.confirm = value()?,
            _ => bail!("unknown option {argument}\n\n{USAGE}"),
        }
    }
    if options.host.trim().is_empty() {
        bail!("--host may not be empty");
    }
    if options.host != DEFAULT_HOST && !options.allow_custom_host {
        bail!(
            "custom tablet addresses require --allow-custom-host; normal installations use the direct USB address {DEFAULT_HOST}"
        );
    }
    if options.delete_android_data && !matches!(options.verb.as_str(), "install" | "uninstall") {
        bail!("--delete-android-data is only valid with install or uninstall");
    }
    if options.verb != "restore" && options.backup_set.is_some() {
        bail!("--backup-set is only valid with restore");
    }
    if options.backup_dir.is_some() && options.verb != "install" {
        bail!("--backup-dir is only valid with install");
    }
    if options.verb == "install" && (options.cache_dir_explicit || options.log_dir_explicit) {
        bail!(
            "install stores its verified downloads and diagnostic log inside --backup-dir; --cache-dir and --log-dir cannot override that workspace"
        );
    }
    if options.release.is_some() && !matches!(options.verb.as_str(), "install" | "boot-android") {
        bail!("--release is only valid with install or boot-android");
    }
    if !options.execute && !options.confirm.is_empty() {
        bail!("--confirm only has meaning together with --execute");
    }
    Ok(options)
}

/// Renders executor progress on stderr, throttled to one update per whole
/// percent. Device streams report every small chunk; echoing all of them can
/// turn a redirected CLI run into gigabytes of repeated terminal lines.
#[derive(Default)]
struct TtySink {
    usage: UsageOperation,
    last_percent: Mutex<Option<(usize, u8, u8)>>,
}

impl ProgressSink for TtySink {
    fn on_usage(&self, signal: UsageSignal) {
        self.usage.record(signal);
    }
    fn on_step(&self, progress: StepProgress) {
        let step_percent = progress
            .fraction
            .map(|fraction| (fraction.clamp(0.0, 1.0) * 100.0).round() as u8);
        let overall_percent = (progress.overall_fraction.clamp(0.0, 1.0) * 100.0).floor() as u8;
        if progress.state != "done" {
            if let Some(percent) = step_percent {
                let mut last = self.last_percent.lock().expect("progress lock poisoned");
                if *last == Some((progress.index, percent, overall_percent)) {
                    return;
                }
                *last = Some((progress.index, percent, overall_percent));
            }
        }
        let mut err = std::io::stderr().lock();
        let step = step_percent
            .map(|percent| format!(" · step {percent:3}%"))
            .unwrap_or_default();
        let _ = write!(
            err,
            "\r[{overall_percent:3}% overall · {}/{}{step}] {} — {}\x1b[K",
            progress.index + 1,
            progress.total,
            progress.title,
            progress.detail
        );
        if progress.state == "done" {
            let _ = writeln!(err);
            *self.last_percent.lock().expect("progress lock poisoned") = None;
        }
        let _ = err.flush();
    }
}

async fn load_manifest(
    source: &str,
    diagnostics: &DiagnosticLog,
    state_dir: &std::path::Path,
) -> Result<core::ReleaseIndex> {
    let mode = distribution_mode();
    let mut index = if source.starts_with("https://") {
        let text = download_https_text(source, MAX_RELEASE_INDEX_BYTES)
            .await
            .with_context(|| format!("cannot load the release list at {source}"))?;
        let trust_store = CatalogTrustStore::new(state_dir);
        let compiled_floor = core::installer_build_config().minimum_catalog_sequence;
        let minimum_sequence = trust_store
            .minimum_sequence(compiled_floor)
            .context("cannot read local catalog anti-rollback state")?;
        let policy = core::CatalogTrustPolicy::current(minimum_sequence)
            .map_err(|error| anyhow!(error.to_string()))?;
        let verified = core::verify_signed_release_index(
            &text,
            &core::installer_build_config().trusted_release_keys_json(),
            policy,
        )
        .map_err(|error| anyhow!("{error}"))?;
        let sequence = verified.sequence;
        let key_ids = verified.key_ids.clone();
        let index = verified
            .index
            .for_distribution(mode)
            .map_err(|error| anyhow!("{error}"))?;
        trust_store
            .record_verified(sequence)
            .context("cannot persist local catalog anti-rollback state")?;
        diagnostics.record(
            "release_index_authenticated",
            serde_json::json!({
                "signature": "ed25519",
                "key_ids": key_ids,
                "signature_threshold": core::installer_build_config().trusted_release_keys.threshold,
                "catalog_sequence": sequence,
                "minimum_sequence": minimum_sequence,
                "adjacent_checksum_files_trusted": false,
            }),
        );
        index
    } else if source.starts_with("http://") {
        bail!("release indexes may only be fetched over https")
    } else {
        if mode == core::DistributionMode::Test {
            bail!("test installer builds accept only the compiled signed HTTPS catalog; local manifests are disabled")
        }
        let text = std::fs::read_to_string(source)
            .with_context(|| format!("cannot read local release index {source}"))?;
        core::ReleaseIndex::parse_local(&text).map_err(|error| anyhow!("{error}"))?
    };

    if mode == core::DistributionMode::Test {
        let mut active = Vec::with_capacity(index.releases.len());
        for release in index.releases {
            diagnostics.record(
                "test_release_probe_started",
                serde_json::json!({ "release_id": &release.id }),
            );
            match verify_live_test_artifact(&release.boot_writers).await {
                Ok(()) => {
                    diagnostics.record(
                        "test_release_probe_passed",
                        serde_json::json!({ "release_id": &release.id }),
                    );
                    active.push(release);
                }
                Err(error) => diagnostics.record(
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
            bail!("this test installer has no active test release; its '-test' release folder may have been withdrawn, and cached payloads cannot be used")
        }
    }
    Ok(index)
}

async fn load_manifest_logged(
    source: &str,
    diagnostics: &DiagnosticLog,
    state_dir: &std::path::Path,
) -> Result<core::ReleaseIndex> {
    if source.starts_with("https://") {
        diagnostics.add_redaction(source, "<release-index-url>");
    }
    diagnostics.record(
        "release_index_requested",
        serde_json::json!({
            "source_kind": if source.starts_with("https://") { "signed_https" } else { "local_file" },
            "uses_default_source": source == core::installer_build_config().release_index_url,
            "distribution_mode": distribution_mode().as_str(),
        }),
    );
    match load_manifest(source, diagnostics, state_dir).await {
        Ok(index) => {
            diagnostics.record(
                "release_index_loaded",
                serde_json::json!({
                    "distribution_mode": distribution_mode().as_str(),
                    "release_count": index.releases.len(),
                    "release_ids": index.releases.iter().map(|release| &release.id).collect::<Vec<_>>(),
                }),
            );
            Ok(index)
        }
        Err(error) => {
            diagnostics.record_error("release_index_failed", &error);
            Err(error)
        }
    }
}

async fn read_facts(device: &mut Device) -> Result<core::DeviceFacts> {
    let output = device.exec(core::INVENTORY_SCRIPT).await?;
    let text = output.ok()?.to_string();
    core::DeviceFacts::parse(&text).map_err(|error| anyhow!("{error}"))
}

fn print_checks(preflight: &core::Preflight) {
    for check in &preflight.checks {
        let glyph = match check.status {
            core::Status::Pass => "ok  ",
            core::Status::Warn => "warn",
            core::Status::Blocked => "STOP",
        };
        println!("{glyph}  {} - {}", check.title, check.detail);
        match &check.remedy {
            Some(core::Remedy::Manual { instructions }) => println!("      -> {instructions}"),
            Some(core::Remedy::Automatic { label, .. }) => {
                println!("      -> the confirmed install plan will: {label}")
            }
            Some(core::Remedy::UpdateStock {
                device_os,
                needed_os,
            }) => println!(
                "      -> stock {device_os} has no matching image; update to {needed_os} \
                 only if the tablet offers exactly that version (run `update-stock` for instructions)"
            ),
            Some(core::Remedy::Impossible { reason }) => println!("      -> {reason}"),
            None => {}
        }
    }
}

fn print_plan(plan: &core::Plan) {
    println!("\n{}", plan.summary);
    for (index, step) in plan.steps.iter().enumerate() {
        let marker = if step.is_destructive() { "!" } else { " " };
        println!("  {marker} {:2}. {}", index + 1, step.title());
    }
    print_stock_update_guide(plan);
}

fn print_stock_update_guide(plan: &core::Plan) {
    if let Some(guide) = &plan.stock_update {
        println!("\nManual steps on the tablet (still required):");
        for (index, instruction) in guide.instructions.iter().enumerate() {
            println!("  {}. {instruction}", index + 1);
        }
    }
}

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    match arguments.get(1).map(String::as_str) {
        Some("--help" | "-h" | "help") | None => {
            println!("{USAGE}");
            return;
        }
        Some("--version" | "-V") => {
            println!(
                "rm-android-cli {} ({}; {})",
                env!("CARGO_PKG_VERSION"),
                build_identity(),
                distribution_mode().as_str()
            );
            return;
        }
        _ => {}
    }
    eprintln!("RISKS AND USAGE COUNTS\n{}\n", core::INITIAL_RISK_NOTICE);
    let diagnostics = match DiagnosticLog::create(&early_log_dir(&arguments), "rm-android-cli") {
        Ok(log) => log,
        Err(error) => {
            eprintln!("error: cannot create the mandatory local diagnostic log: {error:#}");
            std::process::exit(1);
        }
    };
    register_argument_redactions(&diagnostics, &arguments);
    // Record the exact candidate before full argument parsing so even a
    // malformed invocation produces a support log that can be tied back to
    // the binary the tester actually ran.
    diagnostics.record(
        "cli_process_started",
        serde_json::json!({
            "app_version": env!("CARGO_PKG_VERSION"),
            "build_id": build_identity(),
            "distribution_mode": distribution_mode().as_str(),
        }),
    );
    let mut options = match parse(arguments) {
        Ok(options) => options,
        Err(error) => {
            diagnostics.record_error("argument_parse_failed", &error);
            eprintln!("error: {error:#}");
            eprintln!("Diagnostic log: {}", diagnostics.path().display());
            std::process::exit(1);
        }
    };
    eprintln!(
        "DATA AND SERVICE NOTICE\nUsage counts: {}. Included with acceptance of --acknowledge-risk.\n\
Counts cover installation starts/outcomes, slot switches, Android launches and\n\
builds downloaded/installed. No user/tablet ID, fingerprint, IP address or\n\
individual event history is stored in these totals. Downloads and counts use\n\
the same server, which receives connection details such as your IP address,\n\
request time, file and transfer size. We retain aggregate totals and only the\n\
technical information needed to deliver, secure and troubleshoot the service.\n\
Tablet checks and diagnostic logs stay on this\n\
computer. Documents, account data, passwords and diagnostic logs are not\n\
uploaded with usage reports.\n",
        if !UsageClient::available() {
            "unavailable in this build"
        } else {
            "always enabled"
        }
    );
    diagnostics.add_redaction(options.host.trim(), "<tablet-address>");
    diagnostics.add_path_redaction(&options.cache_dir, "<cache-directory>");
    diagnostics.add_path_redaction(&options.state_dir, "<state-directory>");
    diagnostics.add_path_redaction(&options.log_dir, "<log-directory>");
    for (path, label) in [
        (options.backup_dir.as_ref(), "<backup-directory>"),
        (options.backup_set.as_ref(), "<restore-set>"),
    ] {
        if let Some(path) = path {
            diagnostics.add_path_redaction(path, label);
        }
    }
    if options.verb == "install" {
        if let Some(selected) = options.backup_dir.clone() {
            let workspace =
                match InstallationWorkspace::allocate(&selected, &diagnostics.session_id()) {
                    Ok(workspace) => workspace,
                    Err(error) => {
                        diagnostics.record_error("installation_workspace_creation_failed", &error);
                        eprintln!(
                            "error: cannot prepare the selected installation folder: {error:#}"
                        );
                        eprintln!("Diagnostic log: {}", diagnostics.path().display());
                        std::process::exit(1);
                    }
                };
            if let Err(error) = diagnostics.relocate(&workspace.logs) {
                diagnostics.record_error("diagnostic_log_relocation_failed", &error);
                eprintln!("error: cannot move the diagnostic log into the selected installation folder: {error:#}");
                eprintln!("Diagnostic log: {}", diagnostics.path().display());
                std::process::exit(1);
            }
            options.cache_dir = workspace.downloads;
            options.backup_dir = Some(workspace.backup);
            options.log_dir = workspace.logs;
        }
    }
    if !options.manifest.starts_with("https://") {
        diagnostics.add_path_redaction(
            std::path::Path::new(&options.manifest),
            "<local-release-index>",
        );
    } else {
        diagnostics.add_redaction(&options.manifest, "<release-index-url>");
    }
    match &options.auth {
        Some(Auth::Password(password)) => {
            diagnostics.add_secret(password);
        }
        Some(Auth::KeyFile(path)) => {
            diagnostics.add_path_redaction(path, "<ssh-private-key>");
        }
        None => {}
    }
    diagnostics.record(
        "cli_started",
        serde_json::json!({
            "app_version": env!("CARGO_PKG_VERSION"),
            "build_id": build_identity(),
            "distribution_mode": distribution_mode().as_str(),
            "verb": &options.verb,
            "execute": options.execute,
        }),
    );
    eprintln!("Diagnostic log: {}", diagnostics.path().display());
    if let Err(error) = run(options, diagnostics.clone()).await {
        diagnostics.record_error("session_failed", &error);
        eprintln!("error: {error:#}");
        eprintln!("Diagnostic log: {}", diagnostics.path().display());
        std::process::exit(1);
    }
    diagnostics.record("session_completed", serde_json::json!({}));
}

async fn run(options: Options, diagnostics: DiagnosticLog) -> Result<()> {
    if !options.acknowledge_risk {
        bail!("device risks and usage counts were not accepted; read the notice and pass --acknowledge-risk to continue");
    }
    let auth = options.auth.clone().ok_or_else(|| {
        anyhow!("no credentials: pass --identity, --password-env or --password-file")
    })?;
    diagnostics.record(
        "connection_started",
        serde_json::json!({
            "uses_default_host": options.host == "10.11.99.1",
            "authentication": auth.method_name()
        }),
    );
    let host_trust = HostKeyTrustStore::new(&options.state_dir);
    if options.trust_new_host_key {
        let removed = host_trust
            .forget()
            .context("cannot forget the previous tablet SSH identity")?;
        diagnostics.record(
            "tablet_host_trust_reset",
            serde_json::json!({ "previous_identity_removed": removed }),
        );
    }
    let trusted_fingerprint = host_trust
        .trusted_fingerprint(&options.host)
        .context("cannot read the saved tablet SSH identity")?;
    let mut device = match trusted_fingerprint.as_deref() {
        Some(fingerprint) => {
            Device::connect_pinned(&options.host, "root", auth, fingerprint).await?
        }
        None => Device::connect(&options.host, "root", auth).await?,
    };
    device.set_diagnostics(diagnostics.clone());
    if let Some(fingerprint) = &device.host_fingerprint {
        eprintln!("tablet host key: {fingerprint}");
    }
    let facts = read_facts(&mut device).await?;
    host_trust
        .record_verified(
            &options.host,
            device
                .host_fingerprint
                .as_deref()
                .context("tablet did not provide an SSH host-key fingerprint")?,
            &facts.serial_hash,
        )
        .context("cannot save the verified tablet SSH identity")?;
    diagnostics.record(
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
    let journal_store = JournalStore::new(&options.state_dir)?;
    let device_id: String = facts.serial_hash.chars().take(12).collect();
    let pending = journal_store
        .latest_pending(Some(&device_id))
        .context("cannot determine whether an earlier inactive-root write needs recovery")?;
    if let Some(pending) = &pending {
        eprintln!(
            "RECOVERY NEEDED: interrupted session {} reached {} on slot {}.",
            pending.session_id,
            pending
                .current_title
                .as_deref()
                .unwrap_or("an inactive-root write"),
            pending.target_slot.as_str(),
        );
    }

    match options.verb.as_str() {
        "check" => {
            let index =
                load_manifest_logged(&options.manifest, &diagnostics, &options.state_dir).await?;
            let preflight = core::evaluate(&facts, &index);
            diagnostics.record("preflight", serde_json::to_value(&preflight)?);
            print_checks(&preflight);
            if !preflight.may_install() {
                diagnostics.record("check_blocked", serde_json::json!({}));
                std::process::exit(2);
            }
        }

        "install" => {
            let index =
                load_manifest_logged(&options.manifest, &diagnostics, &options.state_dir).await?;
            let preflight = core::evaluate(&facts, &index);
            diagnostics.record("preflight", serde_json::to_value(&preflight)?);
            print_checks(&preflight);
            if !preflight.may_install() {
                bail!("the checks above block an install; follow the displayed recovery or update instructions");
            }
            let release = match &options.release {
                Some(id) => index
                    .releases
                    .iter()
                    .find(|release| &release.id == id)
                    .ok_or_else(|| anyhow!("release {id} is not in the index"))?,
                None => index
                    .installable(&facts)
                    .ok_or_else(|| anyhow!("no release matches this tablet's stock version"))?,
            };
            // The same refusal the rules make, repeated at the edge: an image
            // built on a different stock base cannot drive this display.
            if release.requires_base_os != facts.os_version
                || release.requires_kernel_release != facts.kernel_release
                || release.requires_quill_sha256 != facts.quill_library_sha256
            {
                bail!(
                    "{} does not match this tablet's exact stock OS/kernel/Quill ABI (release OS {}, device OS {})",
                    release.name,
                    release.requires_base_os,
                    facts.os_version
                );
            }
            let plan = core::install_plan_with(
                &facts,
                release,
                core::InstallOptions {
                    replace_android_data: options.delete_android_data,
                },
            );
            print_plan(&plan);
            if !options.execute {
                println!(
                    "\nDry run only. To perform it:\n  rm-android-cli install --backup-dir PATH{} --acknowledge-risk --acknowledge-device-writes --execute --confirm '{}'",
                    if options.delete_android_data {
                        " --delete-android-data"
                    } else {
                        ""
                    },
                    plan.confirmation
                );
                return Ok(());
            }
            if options.confirm != plan.confirmation {
                bail!(
                    "confirmation mismatch; expected exactly '{}'",
                    plan.confirmation
                );
            }
            if !options.acknowledge_device_writes {
                bail!(
                    "{}\nPass --acknowledge-device-writes only if you accept full responsibility.",
                    core::WRITE_RISK_NOTICE
                );
            }
            let backup_dir = options
                .backup_dir
                .clone()
                .ok_or_else(|| anyhow!("choose a backup folder with --backup-dir DIR"))?;
            eprintln!(
                "\nFINAL DEVICE-WRITE DISCLAIMER\n{}\n",
                core::WRITE_RISK_NOTICE
            );
            if distribution_mode() == core::DistributionMode::Test {
                diagnostics.record(
                    "test_release_execution_probe_started",
                    serde_json::json!({ "release_id": &release.id }),
                );
                if let Err(error) = verify_live_test_artifact(&release.boot_writers).await {
                    diagnostics.record(
                        "test_release_execution_probe_failed",
                        serde_json::json!({
                            "release_id": &release.id,
                            "error": format!("{error:#}"),
                        }),
                    );
                    bail!("this test release was withdrawn or cannot be verified live; no installation change was started")
                }
                diagnostics.record(
                    "test_release_execution_probe_passed",
                    serde_json::json!({ "release_id": &release.id }),
                );
            }
            let executor = Executor {
                cache_dir: options.cache_dir.clone(),
                backup_dir,
                state_dir: options.state_dir.clone(),
                diagnostics: Some(diagnostics.clone()),
                cancellation: None,
            };
            let usage_client = UsageClient::configured();
            let result = executor
                .run(
                    &TtySink {
                        usage: UsageOperation::new(usage_client.clone(), Some(&release.id)),
                        ..Default::default()
                    },
                    &mut device,
                    &plan,
                    &facts,
                    &options.confirm,
                    core::WRITE_RISK_ACKNOWLEDGEMENT,
                )
                .await;
            usage_client.flush().await;
            result?;
            println!("\nAndroid is installed and running. It remains the default after restart; untouched stock is retained as the vendor failure fallback.");
        }

        "boot-android" => {
            let profiles = core::embedded_boot_profiles().map_err(|error| anyhow!(error))?;
            let profile = profiles.installed(&facts).map_err(|error| anyhow!(error))?;
            if options
                .release
                .as_ref()
                .is_some_and(|id| *id != profile.release.id)
            {
                bail!("requested release does not match the installed Android release");
            }
            let plan = core::boot_android_plan(&facts, profile);
            print_plan(&plan);
            if !options.execute {
                println!(
                    "\nDry run only. This action verifies the existing installation and changes no root files. To perform it:\n  rm-android-cli boot-android --acknowledge-risk --acknowledge-device-writes --execute --confirm '{}'",
                    plan.confirmation
                );
                return Ok(());
            }
            if options.confirm != plan.confirmation {
                bail!(
                    "confirmation mismatch; expected exactly '{}'",
                    plan.confirmation
                );
            }
            if !options.acknowledge_device_writes {
                bail!(
                    "{}\nPass --acknowledge-device-writes only if you accept full responsibility.",
                    core::WRITE_RISK_NOTICE
                );
            }
            eprintln!(
                "\nFINAL DEVICE-WRITE DISCLAIMER\n{}\n",
                core::WRITE_RISK_NOTICE
            );
            let executor = Executor {
                cache_dir: options.cache_dir.clone(),
                backup_dir: options.state_dir.join("unused-backups"),
                state_dir: options.state_dir.clone(),
                diagnostics: Some(diagnostics.clone()),
                cancellation: None,
            };
            let usage_client = UsageClient::configured();
            let result = executor
                .run(
                    &TtySink {
                        usage: UsageOperation::new(usage_client.clone(), Some(&profile.release.id)),
                        ..Default::default()
                    },
                    &mut device,
                    &plan,
                    &facts,
                    &options.confirm,
                    core::WRITE_RISK_ACKNOWLEDGEMENT,
                )
                .await;
            usage_client.flush().await;
            result?;
            println!("\nThe verified Android installation is running and remains the default after later power-ons.");
        }

        "update-stock" => {
            let index =
                load_manifest_logged(&options.manifest, &diagnostics, &options.state_dir).await?;
            let plan = core::update_stock_plan(&facts, &index).map_err(anyhow::Error::msg)?;
            print_plan(&plan);
            if !options.execute {
                println!(
                    "\nDry run only. To perform it:\n  rm-android-cli update-stock --acknowledge-risk --acknowledge-device-writes --execute --confirm '{}'",
                    plan.confirmation
                );
                return Ok(());
            }
            if options.confirm != plan.confirmation {
                bail!(
                    "confirmation mismatch; expected exactly '{}'",
                    plan.confirmation
                );
            }
            if !options.acknowledge_device_writes {
                bail!(
                    "{}\nPass --acknowledge-device-writes only if you accept full responsibility.",
                    core::WRITE_RISK_NOTICE
                );
            }
            eprintln!(
                "\nFINAL DEVICE-WRITE DISCLAIMER\n{}\n",
                core::WRITE_RISK_NOTICE
            );
            let executor = Executor {
                cache_dir: options.cache_dir.clone(),
                backup_dir: options.state_dir.join("unused-backups"),
                state_dir: options.state_dir.clone(),
                diagnostics: Some(diagnostics.clone()),
                cancellation: None,
            };
            executor
                .run(
                    &TtySink::default(),
                    &mut device,
                    &plan,
                    &facts,
                    &options.confirm,
                    core::WRITE_RISK_ACKNOWLEDGEMENT,
                )
                .await?;
            println!("\nStock updates re-enabled. The stock OS update still needs to be completed manually.");
            print_stock_update_guide(&plan);
        }

        "restore" | "uninstall" => {
            let action = if options.verb == "restore" {
                if options.delete_android_data {
                    bail!("--delete-android-data is only valid with uninstall");
                }
                core::RecoveryAction::RestoreOnly
            } else if options.delete_android_data {
                core::RecoveryAction::UninstallDeleteData
            } else {
                core::RecoveryAction::UninstallKeepData
            };
            let plan = if action == core::RecoveryAction::RestoreOnly {
                let primary = options
                    .backup_set
                    .clone()
                    .ok_or_else(|| anyhow!("choose the backup folder with --backup-set DIR"))?;
                core::restore_plan(&facts, primary)
            } else {
                core::uninstall_plan(&facts, action).map_err(anyhow::Error::msg)?
            };
            print_plan(&plan);
            if !options.execute {
                println!(
                    "\nDry run only. To perform it, repeat the command with --acknowledge-device-writes --execute --confirm '{}'{}",
                    plan.confirmation,
                    if options.verb == "uninstall" && !options.delete_android_data {
                        ". Android app data will be retained; add --delete-android-data only if permanent deletion is intended"
                    } else {
                        ""
                    }
                );
                return Ok(());
            }
            if options.confirm != plan.confirmation {
                bail!(
                    "confirmation mismatch; expected exactly '{}'",
                    plan.confirmation
                );
            }
            if !options.acknowledge_device_writes {
                bail!(
                    "{}\nPass --acknowledge-device-writes only if you accept full responsibility.",
                    core::WRITE_RISK_NOTICE
                );
            }
            eprintln!(
                "\nFINAL DEVICE-WRITE DISCLAIMER\n{}\n",
                core::WRITE_RISK_NOTICE
            );
            let executor = Executor {
                cache_dir: options.cache_dir.clone(),
                backup_dir: options.state_dir.join("unused-backups"),
                state_dir: options.state_dir.clone(),
                diagnostics: Some(diagnostics.clone()),
                cancellation: None,
            };
            executor
                .run(
                    &TtySink::default(),
                    &mut device,
                    &plan,
                    &facts,
                    &options.confirm,
                    core::WRITE_RISK_ACKNOWLEDGEMENT,
                )
                .await?;
            if options.verb == "restore" {
                println!("\nThe inactive root was restored exactly and fully read back. No boot state changed.");
            } else if options.delete_android_data {
                println!("\nAndroid was removed, including its app data. The stock backup files were retained.");
            } else {
                println!(
                    "\nAndroid was removed. Its app data and the stock backup files were retained."
                );
            }
        }

        _ => unreachable!(),
    }

    device.disconnect().await;
    Ok(())
}

#[cfg(test)]
mod argument_tests {
    use super::*;

    fn arguments(values: &[&str]) -> Vec<String> {
        std::iter::once("rm-android-cli")
            .chain(values.iter().copied())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn usage_counts_are_part_of_the_initial_acceptance_without_an_opt_out() {
        assert!(!parse(arguments(&["check"])).unwrap().acknowledge_risk);
        assert!(
            parse(arguments(&["check", "--acknowledge-risk"]))
                .unwrap()
                .acknowledge_risk
        );
        assert!(parse(arguments(&["check", "--no-share-usage-counts"])).is_err());
    }

    #[test]
    fn diagnostics_honor_the_requested_log_directory_before_full_parsing() {
        let values = arguments(&[
            "install",
            "--acknowledge-risk",
            "--unknown",
            "x",
            "--log-dir",
            "support-logs",
        ]);
        assert_eq!(early_log_dir(&values), PathBuf::from("support-logs"));
    }

    #[test]
    fn uninstall_data_deletion_is_explicit_and_scoped() {
        let parsed = parse(arguments(&[
            "uninstall",
            "--identity",
            "key",
            "--delete-android-data",
        ]))
        .unwrap();
        assert!(parsed.delete_android_data);
        assert!(parse(arguments(&["restore", "--delete-android-data"])).is_err());
        assert!(parse(arguments(&["install", "--backup-set", "primary"])).is_err());
        assert!(parse(arguments(&["uninstall", "--backup-set", "primary"])).is_err());
        assert!(parse(arguments(&["restore", "--backup-set", "primary"])).is_ok());
        assert!(parse(arguments(&["install", "--backup-dir", "backup"])).is_ok());
    }

    #[test]
    fn ambiguous_authentication_and_meaningless_confirmation_are_rejected() {
        assert!(parse(arguments(&[
            "check",
            "--identity",
            "one",
            "--identity",
            "two",
        ]))
        .is_err());
        assert!(parse(arguments(&["check", "--confirm", "not-executed"])).is_err());
        assert!(parse(arguments(&[
            "install",
            "--backup-dir",
            "workspace",
            "--cache-dir",
            "somewhere-else",
        ]))
        .is_err());
        assert!(parse(arguments(&[
            "install",
            "--backup-dir",
            "workspace",
            "--log-dir",
            "somewhere-else",
        ]))
        .is_err());
    }
}
