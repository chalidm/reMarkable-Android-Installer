// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! The SSH transport to the tablet.
//!
//! The tablet's only link is USB, which carries SSH on 10.11.99.1. Everything
//! here is transport: it runs commands the core crate produced and moves bytes.
//! It deliberately contains no rules about what is safe to run.

use anyhow::{anyhow, bail, Context, Result};
use russh::client::{self, Handle, Msg};
use russh::{Channel, ChannelMsg, Disconnect};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::diagnostics::DiagnosticLog;

pub const DEFAULT_HOST: &str = "10.11.99.1";
pub const DEFAULT_USER: &str = "root";

/// How long the armed stock selector waits for the queued reboot before it
/// rolls itself back. A healthy shutdown from a running Android session can
/// legitimately take minutes: the container alone is allowed 45 seconds, then
/// displayd, Bluetooth and the sleep coordinator, then the runtime unmounts
/// and the Android data-image sync. The old 45-second timer raced that
/// shutdown and reverted the selector mid-reboot, which booted Android again.
/// A failed reboot *request* is now detected immediately, so this timer only
/// has to cover a system that accepted the request and then wedged.
const STOCK_RETURN_WATCHDOG_SECONDS: u32 = 300;

/// rm-android-container.service alone is allowed TimeoutStopSec=45, followed by
/// displayd, Bluetooth, the sleep coordinator, the runtime unmounts and the
/// Android data-image sync. The rollback must outlast all of that.
const _: () = assert!(
    STOCK_RETURN_WATCHDOG_SECONDS >= 180,
    "the rollback timer must not race the tablet's own shutdown"
);

/// Refuse to undo an armed boot selector while the tablet is actually
/// rebooting. The rollback may only run when systemd positively reports a
/// live, non-stopping system with no shutdown job queued. "stopping", an
/// unreachable bus and any unknown answer all mean the shutdown is already
/// under way, so the armed stock selector must stand. Failing this way round
/// is the safe direction: leaving it armed boots the stock slot, which is
/// exactly what the operator asked for.
const SELECTOR_REVERT_GUARD_SH: &str = r#"rm_selector_revert_is_safe() {
    revert_state="$(systemctl is-system-running 2>/dev/null || :)"
    case "$revert_state" in
        running|degraded|maintenance|initializing|starting) ;;
        *) return 1 ;;
    esac
    if systemctl list-jobs 2>/dev/null | grep -Eq '(reboot|shutdown|halt|poweroff|final)\.target'; then
        return 1
    fi
    return 0
}"#;

const AWAKE_HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
const AWAKE_HEARTBEAT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
const AWAKE_HEARTBEAT: &str = "RMINSTALLER_PULSE\n";
const AWAKE_HEARTBEAT_ACK: &str = "RMINSTALLER_AWAKE_PULSE";
const AWAKE_HELPER_PATH: &str = "/run/rm-android-installer-awake/rm-installer-tablet-awake-aarch64";
const AWAKE_HELPER: &[u8] = include_bytes!("../assets/rm-installer-tablet-awake-aarch64");

// Dropbear 2025.88, shipped on Chiappa 3.27, rejects a large SSH `exec`
// request with "String too long" and closes the whole connection.  Long
// reviewed scripts therefore travel as channel data to a tiny `sh -s` exec;
// short commands retain the direct path.  This is a transport choice only:
// both forms run under the stock /bin/sh and preserve stdout, stderr and the
// mandatory remote exit-status packet.
const MAX_INLINE_EXEC_BYTES: usize = 4096;

fn stream_exec_script(command: &str) -> bool {
    command.len() > MAX_INLINE_EXEC_BYTES
}

const AWAKE_GUARD_COMMAND: &str = r#"set -eu
base=/run/rm-android-installer-awake
tokens=$base/tokens
owned=$base/installer-owned-masks
helper=$base/rm-installer-tablet-awake-aarch64
mkdir -p "$tokens"
for stale in "$tokens"/*; do
    test -e "$stale" || continue
    pid=${stale##*/}
    kill -0 "$pid" 2>/dev/null || rm -f "$stale"
done
token=$tokens/$$
wake_name=rm-android-installer-$$
: > "$token"
if ! test -e "$owned"; then
    : > "$owned"
    for unit in sleep.target suspend.target hibernate.target hybrid-sleep.target suspend-then-hibernate.target; do
        if test "$(readlink "/run/systemd/system/$unit" 2>/dev/null || true)" = /dev/null; then
            continue
        fi
        if systemctl mask --runtime "$unit" >/dev/null 2>&1; then
            printf '%s\n' "$unit" >> "$owned"
        fi
    done
fi
wake_held=no
if test -w /sys/power/wake_lock && test -w /sys/power/wake_unlock; then
    printf '%s\n' "$wake_name" > /sys/power/wake_lock
    wake_held=yes
fi
cleanup_installer_awake() {
    status=$?
    trap - EXIT HUP INT TERM
    if test "$wake_held" = yes; then
        printf '%s\n' "$wake_name" > /sys/power/wake_unlock 2>/dev/null || :
    fi
    rm -f "$token"
    if ! ls -A "$tokens" 2>/dev/null | grep -q .; then
        if test -f "$owned"; then
            while read -r unit; do
                test -n "$unit" || continue
                systemctl unmask --runtime "$unit" >/dev/null 2>&1 || :
            done < "$owned"
        fi
        rm -rf "$base"
    fi
    exit "$status"
}
trap cleanup_installer_awake EXIT HUP INT TERM
modprobe uinput >/dev/null 2>&1 || :
test -c /dev/uinput
test -x "$helper"
RMINSTALLER_ACTIVITY_HELPER="$helper" \
    systemd-inhibit --what=idle:sleep --who='reMarkable Android installer' \
    --why='active installer connection' --mode=block \
    sh -c 'exec "$RMINSTALLER_ACTIVITY_HELPER"'
"#;

fn record_awake_failure(
    diagnostics: &Arc<StdMutex<Option<DiagnosticLog>>>,
    already_recorded: &AtomicBool,
    reason: impl Into<String>,
) {
    if already_recorded.swap(true, Ordering::SeqCst) {
        return;
    }
    let log = diagnostics.lock().ok().and_then(|slot| slot.clone());
    if let Some(log) = log {
        log.record(
            "tablet_awake_heartbeat_failed",
            serde_json::json!({ "reason": reason.into() }),
        );
    }
}

/// Owns the long-lived inhibitor channel and actively resets Xochitl's
/// independent display-idle timer. Merely enabling SSH keepalives does not do
/// that: those packets never enter the tablet's input activity path.
struct AwakeGuard {
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
    diagnostics: Arc<StdMutex<Option<DiagnosticLog>>>,
}

impl AwakeGuard {
    fn start(channel: Channel<Msg>) -> Self {
        let (mut reader, writer) = channel.split();
        let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
        let diagnostics = Arc::new(StdMutex::new(None::<DiagnosticLog>));
        let task_diagnostics = Arc::clone(&diagnostics);
        let failure_recorded = Arc::new(AtomicBool::new(false));
        let task_failure_recorded = Arc::clone(&failure_recorded);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(AWAKE_HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // `interval` ticks immediately. The helper already emitted one
            // KEY_WAKEUP before announcing readiness, so the next pulse is due
            // one complete interval later.
            ticker.tick().await;
            let mut output = String::new();
            let mut confirmed = false;

            loop {
                tokio::select! {
                    _ = &mut cancelled => break,
                    _ = ticker.tick() => {
                        if let Err(error) = writer.data(AWAKE_HEARTBEAT.as_bytes()).await {
                            record_awake_failure(
                                &task_diagnostics,
                                &task_failure_recorded,
                                format!("could not send the 30-second activity pulse: {error}"),
                            );
                            break;
                        }
                    }
                    message = reader.wait() => {
                        match message {
                            Some(ChannelMsg::Data { data }) => {
                                output.push_str(&String::from_utf8_lossy(&data));
                                while let Some(newline) = output.find('\n') {
                                    let line = output[..newline].trim().to_string();
                                    output.drain(..=newline);
                                    if line == AWAKE_HEARTBEAT_ACK && !confirmed {
                                        confirmed = true;
                                        let log = task_diagnostics
                                            .lock()
                                            .ok()
                                            .and_then(|slot| slot.clone());
                                        if let Some(log) = log {
                                            log.record(
                                                "tablet_awake_heartbeat_confirmed",
                                                serde_json::json!({
                                                    "interval_seconds": AWAKE_HEARTBEAT_INTERVAL.as_secs(),
                                                    "input_event": "KEY_WAKEUP",
                                                }),
                                            );
                                        }
                                    }
                                }
                            }
                            Some(ChannelMsg::ExtendedData { data, .. }) => {
                                record_awake_failure(
                                    &task_diagnostics,
                                    &task_failure_recorded,
                                    format!(
                                        "tablet activity helper reported: {}",
                                        String::from_utf8_lossy(&data).trim()
                                    ),
                                );
                            }
                            Some(ChannelMsg::ExitStatus { exit_status }) => {
                                record_awake_failure(
                                    &task_diagnostics,
                                    &task_failure_recorded,
                                    format!("tablet activity helper exited with status {exit_status}"),
                                );
                                break;
                            }
                            None => {
                                record_awake_failure(
                                    &task_diagnostics,
                                    &task_failure_recorded,
                                    "tablet activity-helper channel closed unexpectedly",
                                );
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
            let _ = writer.eof().await;
            let _ = writer.close().await;
        });
        Self {
            cancel: Some(cancel),
            task: Some(task),
            diagnostics,
        }
    }

    fn set_diagnostics(&self, diagnostics: DiagnosticLog) {
        if let Ok(mut slot) = self.diagnostics.lock() {
            *slot = Some(diagnostics);
        }
    }

    async fn shutdown(mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if let Some(mut task) = self.task.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(3), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

/// How to authenticate. Stored (not just used once) because a plan that
/// reboots the tablet must be able to open a fresh session afterwards.
#[derive(Clone)]
pub enum Auth {
    /// The password from Settings > General > Help > Copyrights and licenses.
    Password(Zeroizing<String>),
    /// An Ed25519/ECDSA private key file, for tablets that have one installed.
    KeyFile(PathBuf),
}

impl Auth {
    pub fn password(password: String) -> Self {
        Self::Password(Zeroizing::new(password))
    }

    pub fn method_name(&self) -> &'static str {
        match self {
            Self::Password(_) => "password",
            Self::KeyFile(_) => "key",
        }
    }
}

/// Verify the SSH server identity before credentials are sent. An initial
/// direct-USB connection may deliberately use trust-on-first-use; every
/// reconnect is pinned to the exact key authenticated by that first session.
struct VerifyUsbLink {
    fingerprint: Arc<std::sync::Mutex<Option<String>>>,
    expected_fingerprint: Option<String>,
    mismatch: Arc<AtomicBool>,
}

impl client::Handler for VerifyUsbLink {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKey,
    ) -> Result<bool, Self::Error> {
        let observed = server_public_key
            .fingerprint(russh::keys::HashAlg::Sha256)
            .to_string();
        if let Ok(mut slot) = self.fingerprint.lock() {
            *slot = Some(observed.clone());
        }
        let accepted = self
            .expected_fingerprint
            .as_ref()
            .map(|expected| expected == &observed)
            .unwrap_or(true);
        if !accepted {
            self.mismatch.store(true, Ordering::Release);
        }
        Ok(accepted)
    }
}

pub struct Device {
    handle: Handle<VerifyUsbLink>,
    /// A live stock-side awake guard. Its task sends an acknowledged activity
    /// pulse every 30 seconds; dropping it releases the input helper, logind
    /// inhibitor, kernel wake lock, and installer-owned sleep-target masks.
    sleep_inhibitor: Option<AwakeGuard>,
    pub host_fingerprint: Option<String>,
    host: String,
    user: String,
    auth: Auth,
    /// Process-local private half of the public key staged only across a
    /// confirmed reboot. It is preferred on reconnect but never persisted.
    reboot_key: Option<Arc<russh::keys::PrivateKey>>,
    ephemeral_key_marker: Option<String>,
    diagnostics: Option<DiagnosticLog>,
}

pub struct Output {
    pub status: u32,
    pub stdout: String,
    pub stderr: String,
}

fn validate_root_partition(partition: &str) -> Result<()> {
    if !matches!(partition, "/dev/mmcblk0p2" | "/dev/mmcblk0p3") {
        bail!("refusing unsupported block-device path {partition:?}");
    }
    Ok(())
}

fn validate_clone_request(
    source_partition: &str,
    target_partition: &str,
    byte_count: u64,
) -> Result<()> {
    validate_root_partition(source_partition)?;
    validate_root_partition(target_partition)?;
    if source_partition == target_partition {
        bail!("refusing to clone a root partition onto itself");
    }
    const MIB: u64 = 1024 * 1024;
    if byte_count == 0 || !byte_count.is_multiple_of(MIB) {
        bail!("refusing a clone over a non-MiB-aligned length ({byte_count} bytes)");
    }
    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// The executor's complete device-facing surface. Keeping this boundary small
/// lets release tests inject disconnects, truncated transfers and unexpected
/// state without putting a physical tablet at risk. [`Device`] is the SSH
/// implementation used by both public shells.
#[async_trait::async_trait]
pub trait DeviceTransport: Send {
    async fn exec(&mut self, command: &str) -> Result<Output>;
    async fn exec_with_progress(
        &mut self,
        command: &str,
        progress: &mut (dyn FnMut(&'static str) + Send),
    ) -> Result<Output> {
        let output = self.exec(command).await?;
        crate::command_progress::ProgressLines::default().push(output.stdout.as_bytes(), progress);
        Ok(output)
    }
    async fn write_block_device(
        &mut self,
        partition: &str,
        source: &Path,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64>;
    async fn clone_block_device(
        &mut self,
        source_partition: &str,
        target_partition: &str,
        byte_count: u64,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<()>;
    async fn hash_block_device(
        &mut self,
        partition: &str,
        byte_count: u64,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<String>;
    async fn read_block_device(
        &mut self,
        partition: &str,
        byte_count: u64,
        destination: &Path,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<String>;
    async fn remote_file_sha256(&mut self, path: &str) -> Result<Option<String>>;
    async fn upload(
        &mut self,
        source: &Path,
        destination: &str,
        mode: u32,
        expected_sha256: &str,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<()>;
    async fn write_remote_file(
        &mut self,
        destination: &str,
        contents: &[u8],
        mode: u32,
    ) -> Result<()>;
    async fn prepare_reboot_access(&mut self) -> Result<()>;
    async fn clear_reboot_access(&mut self) -> Result<()>;
    async fn reconnect(&mut self) -> Result<()>;
    async fn disconnect(&mut self);
}

fn safe_remote_output(output: &str) -> String {
    const MAX_BYTES: usize = 8 * 1024;
    let mut safe = output
        .lines()
        .map(|line| {
            if let Some(value) = line.strip_prefix("serial_hash=") {
                format!(
                    "serial_hash={}…",
                    value.chars().take(12).collect::<String>()
                )
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if safe.len() > MAX_BYTES {
        let mut boundary = MAX_BYTES;
        while !safe.is_char_boundary(boundary) {
            boundary -= 1;
        }
        safe.truncate(boundary);
        safe.push_str("<truncated>");
    }
    safe
}

impl Output {
    pub fn ok(&self) -> Result<&str> {
        if self.status != 0 {
            bail!(
                "the tablet returned status {}: {}",
                self.status,
                if self.stderr.trim().is_empty() {
                    self.stdout.trim()
                } else {
                    self.stderr.trim()
                }
            );
        }
        Ok(self.stdout.trim())
    }
}

impl Device {
    pub async fn connect(host: &str, user: &str, auth: Auth) -> Result<Device> {
        Self::connect_with_reboot_key(host, user, auth, None, None).await
    }

    /// Connect only if the server presents the previously trusted host key.
    /// Authentication is never attempted after a key mismatch.
    pub async fn connect_pinned(
        host: &str,
        user: &str,
        auth: Auth,
        expected_fingerprint: &str,
    ) -> Result<Device> {
        if expected_fingerprint.trim().is_empty() {
            bail!("refusing an empty SSH host-key pin");
        }
        Self::connect_with_reboot_key(
            host,
            user,
            auth,
            None,
            Some(expected_fingerprint.to_string()),
        )
        .await
    }

    async fn connect_with_reboot_key(
        host: &str,
        user: &str,
        auth: Auth,
        reboot_key: Option<Arc<russh::keys::PrivateKey>>,
        expected_fingerprint: Option<String>,
    ) -> Result<Device> {
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(std::time::Duration::from_secs(600)),
            // Artifact downloads are host-local and can exceed the inactivity
            // timeout. Keep the authenticated USB session alive while the
            // installer and its remote sleep inhibitor are still present.
            keepalive_interval: Some(std::time::Duration::from_secs(30)),
            keepalive_max: 4,
            ..Default::default()
        });
        let fingerprint = Arc::new(std::sync::Mutex::new(None));
        let mismatch = Arc::new(AtomicBool::new(false));
        let handler = VerifyUsbLink {
            fingerprint: Arc::clone(&fingerprint),
            expected_fingerprint,
            mismatch: Arc::clone(&mismatch),
        };
        let mut handle = match client::connect(config, (host, 22), handler).await {
            Ok(handle) => handle,
            Err(error) if mismatch.load(Ordering::Acquire) => {
                return Err(error)
                    .context("the tablet SSH host key changed; credentials were not sent")
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot reach the tablet at {host}. Is the USB cable connected?")
                })
            }
        };

        let authentication = if let Some(key) = &reboot_key {
            handle
                .authenticate_publickey(
                    user,
                    russh::keys::PrivateKeyWithHashAlg::new(Arc::clone(key), None),
                )
                .await
                .context("the tablet refused the temporary reboot-key conversation")?
        } else {
            match &auth {
                Auth::Password(password) => handle
                    // russh owns its authentication packet value. Keep our
                    // reconnect credential zeroized; this short-lived copy is
                    // dropped immediately after authentication completes.
                    .authenticate_password(user, password.as_str().to_owned())
                    .await
                    .context("the tablet refused the SSH conversation")?,
                Auth::KeyFile(path) => {
                    let key = russh::keys::load_secret_key(path, None)
                        .with_context(|| format!("cannot read the key at {}", path.display()))?;
                    handle
                        .authenticate_publickey(
                            user,
                            russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), None),
                        )
                        .await
                        .context("the tablet refused the SSH conversation")?
                }
            }
        };
        if !authentication.success() {
            bail!(
                "the tablet rejected the credentials. The current password is shown on the \
                 tablet under Settings > General > Help > Copyrights and licenses."
            );
        }
        let host_fingerprint = fingerprint.lock().ok().and_then(|value| value.clone());
        let mut device = Device {
            handle,
            sleep_inhibitor: None,
            host_fingerprint,
            host: host.to_string(),
            user: user.to_string(),
            auth,
            reboot_key,
            ephemeral_key_marker: None,
            diagnostics: None,
        };
        device
            .stage_awake_helper()
            .await
            .context("cannot prepare the tablet activity heartbeat")?;
        device
            .acquire_sleep_inhibitor()
            .await
            .context("cannot keep the tablet awake while the installer is connected")?;
        Ok(device)
    }

    pub fn set_diagnostics(&mut self, diagnostics: DiagnosticLog) {
        if let Some(guard) = &self.sleep_inhibitor {
            guard.set_diagnostics(diagnostics.clone());
        }
        diagnostics.record(
            "tablet_awake_inhibitor_active",
            serde_json::json!({
                "scope": "ssh_connection",
                "what": "30-second KEY_WAKEUP heartbeat + logind idle/sleep + kernel wakelock + runtime sleep targets",
                "heartbeat_interval_seconds": AWAKE_HEARTBEAT_INTERVAL.as_secs(),
                "heartbeat_timeout_seconds": AWAKE_HEARTBEAT_TIMEOUT.as_secs(),
                "input_event": "KEY_WAKEUP",
                "persistent_change": false,
            }),
        );
        self.diagnostics = Some(diagnostics);
    }

    /// Open a fresh session with the stored credentials, replacing the dead
    /// one. Used after a step that reboots the tablet.
    pub async fn reconnect(&mut self) -> Result<()> {
        let diagnostics = self.diagnostics.clone();
        if let Some(log) = &diagnostics {
            log.record("device_reconnect_started", serde_json::json!({}));
        }
        let mut fresh = match Device::connect_with_reboot_key(
            &self.host,
            &self.user,
            self.auth.clone(),
            self.reboot_key.clone(),
            Some(
                self.host_fingerprint
                    .clone()
                    .context("cannot reconnect without the original SSH host-key pin")?,
            ),
        )
        .await
        {
            Ok(fresh) => fresh,
            Err(error) => {
                if let Some(log) = diagnostics {
                    log.record(
                        "device_reconnect_failed",
                        serde_json::json!({ "error": format!("{error:#}") }),
                    );
                }
                return Err(error);
            }
        };
        fresh.ephemeral_key_marker = self.ephemeral_key_marker.clone();
        if let Some(log) = diagnostics {
            fresh.set_diagnostics(log.clone());
            log.record(
                "device_reconnected",
                serde_json::json!({ "host_key_fingerprint": fresh.host_fingerprint }),
            );
        }
        *self = fresh;
        Ok(())
    }

    /// Install a process-local Ed25519 key in the shared root home immediately
    /// before a confirmed reboot. The stock developer password can differ
    /// between the live stock environment and the composed Android host; this
    /// key gives the same installer a deterministic, device-independent way to
    /// verify the selected slot and Android health after that boundary.
    ///
    /// The private half never leaves memory. Older orphaned installer entries
    /// are removed while the authenticated stock session is still available.
    pub async fn prepare_reboot_access(&mut self) -> Result<()> {
        if self.ephemeral_key_marker.is_some() {
            return Ok(());
        }
        let key = Arc::new(
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
                .context("cannot generate the temporary reboot key")?,
        );
        let public = key
            .public_key()
            .to_openssh()
            .context("cannot encode the temporary reboot key")?;
        let key_id = crate::digest::sha256_bytes(public.as_bytes());
        let marker = format!("remarkable-android-installer-temporary-{}", &key_id[..16]);
        let remote_key = format!("/tmp/rm-installer-key-{}", &key_id[..16]);
        let line = format!(
            "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-pty {public} {marker}\n"
        );
        self.write_remote_file(&remote_key, line.as_bytes(), 0o600)
            .await?;
        let command = format!(
            r#"set -eu
incoming={remote_key}
directory=/home/root/.ssh
authorized=$directory/authorized_keys
replacement=$directory/.authorized_keys.rm-installer.$$
cleanup_key_stage() {{ rm -f "$incoming" "$replacement"; }}
trap cleanup_key_stage EXIT HUP INT TERM
umask 077
mkdir -p "$directory"
chmod 0700 "$directory"
test ! -L "$authorized"
touch "$authorized"
test -f "$authorized"
awk '$0 !~ / remarkable-android-installer-temporary-[0-9a-f]+$/ {{ print }}' "$authorized" > "$replacement"
cat "$incoming" >> "$replacement"
chown root:root "$replacement"
chmod 0600 "$replacement"
mv "$replacement" "$authorized"
grep -Fq ' {marker}' "$authorized"
rm -f "$incoming"
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_REBOOT_ACCESS_READY\n'
"#
        );
        let output = self.exec(&command).await?;
        if output.status != 0
            || !output
                .stdout
                .lines()
                .any(|line| line == "RMINSTALLER_REBOOT_ACCESS_READY")
        {
            bail!("tablet did not confirm temporary reboot access");
        }
        self.reboot_key = Some(key);
        self.ephemeral_key_marker = Some(marker);
        if let Some(log) = &self.diagnostics {
            log.record(
                "temporary_reboot_access_ready",
                serde_json::json!({
                    "private_key_persisted": false,
                    "forwarding_allowed": false,
                    "pty_allowed": false,
                }),
            );
        }
        Ok(())
    }

    /// Remove the exact temporary authorized-key entry after Android has
    /// acknowledged health. Removing it does not terminate this already
    /// authenticated SSH connection, so final inventory can still complete.
    pub async fn clear_reboot_access(&mut self) -> Result<()> {
        let Some(marker) = self.ephemeral_key_marker.clone() else {
            return Ok(());
        };
        let command = format!(
            r#"set -eu
directory=/home/root/.ssh
authorized=$directory/authorized_keys
replacement=$directory/.authorized_keys.rm-installer.$$
cleanup_key_remove() {{ rm -f "$replacement"; }}
trap cleanup_key_remove EXIT HUP INT TERM
test -f "$authorized"
test ! -L "$authorized"
awk '$0 !~ / {marker}$/ {{ print }}' "$authorized" > "$replacement"
chown root:root "$replacement"
chmod 0600 "$replacement"
mv "$replacement" "$authorized"
if grep -Fq ' {marker}' "$authorized"; then exit 71; fi
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_REBOOT_ACCESS_REMOVED\n'
"#
        );
        let output = self.exec(&command).await?;
        if output.status != 0
            || !output
                .stdout
                .lines()
                .any(|line| line == "RMINSTALLER_REBOOT_ACCESS_REMOVED")
        {
            bail!("tablet did not confirm removal of temporary reboot access");
        }
        self.reboot_key = None;
        self.ephemeral_key_marker = None;
        if let Some(log) = &self.diagnostics {
            log.record("temporary_reboot_access_removed", serde_json::json!({}));
        }
        Ok(())
    }

    /// Move a connected, composed Android host back to the untouched stock
    /// slot before Recovery is allowed to inspect or write anything. This is
    /// the bridge used after the Android UI's dedicated switcher exposes the
    /// same-slot reMarkable session: the switcher itself does not change A/B.
    ///
    /// The other slot is mounted read-only and proven to match the Android
    /// host's stock base before `rm-slotctl` may select it. A rollback watchdog
    /// restores the running Android selector if the queued reboot never occurs.
    pub async fn reboot_to_stock_for_recovery(
        &mut self,
        facts: &rm_android_installer_core::DeviceFacts,
        timeout: std::time::Duration,
    ) -> Result<rm_android_installer_core::DeviceFacts> {
        if !facts.android_running {
            bail!("the connected root is not an Android host");
        }
        if facts.selected_slot != facts.running_slot {
            bail!("the Android selector is already in transition");
        }
        let android_slot = facts.running_slot;
        let stock_slot = facts.target_slot();
        if facts.root_mounted(stock_slot) {
            bail!("the candidate stock slot is already mounted");
        }
        let stock_partition = stock_slot.root_partition(&facts.mmc_device);
        validate_root_partition(&stock_partition)?;
        let root_state = format!("{}/root_part", facts.lpgpr_dir);
        let error_path = format!("{}/root{}_errcnt", facts.lpgpr_dir, stock_slot.as_str());
        let boot_flow_path = format!("{}/boot_flow", facts.lpgpr_dir);
        let family = facts
            .device_family()
            .ok_or_else(|| anyhow!("the connected reMarkable model is unsupported"))?;
        let stock_fit_name = if family == "chiappa" {
            "fitImage.ahab"
        } else {
            "fitImage"
        };
        let select_confirmation = format!(
            "{family}:{}->{}",
            android_slot.as_str(),
            stock_slot.as_str()
        );
        let restore_confirmation = format!(
            "{family}:restore-running:{}->{}",
            stock_slot.as_str(),
            android_slot.as_str()
        );
        self.prepare_reboot_access().await?;

        let command = format!(
            r#"set -eu
device={device}
root_state={root_state}
android_slot={android_slot}
stock_slot={stock_slot}
stock_partition={stock_partition}
base_os={base_os}
quill_sha256={quill_sha256}
error_path={error_path}
boot_flow_path={boot_flow_path}
stock_fit_name={stock_fit_name}
mountpoint=/tmp/rm-installer-stock-return.$$
slotctl=/usr/sbin/rm-slotctl
stage=initial
armed=0
mounted=0
android_runtime_stopped=0
watchdog_pid=
cleanup_stock_return() {{
    status=$?
    trap - EXIT HUP INT TERM
    if test "$mounted" = 1; then umount "$mountpoint" 2>/dev/null || :; fi
    rmdir "$mountpoint" 2>/dev/null || :
    if test -n "$watchdog_pid"; then kill "$watchdog_pid" 2>/dev/null || :; wait "$watchdog_pid" 2>/dev/null || :; fi
    if test "$armed" = 1; then
        "$slotctl" restore-running --device "$device" --root-state "$root_state" \
            --expected-selected "$stock_slot" --execute --confirm {restore_confirmation} || :
    fi
    if test "$android_runtime_stopped" = 1; then
        systemctl start rm-android-container.service >/dev/null 2>&1 || :
        android_runtime_stopped=0
    fi
    if test "$status" -ne 0; then
        printf 'RMINSTALLER_STOCK_REBOOT_FAILED stage=%s status=%s\n' "$stage" "$status" >&2
    fi
    exit "$status"
}}
trap cleanup_stock_return EXIT HUP INT TERM
stage=prerequisites
for command in cut grep mkdir mount readlink rm rmdir sed sha256sum sleep sync systemctl tail tr umount; do
    command -v "$command" >/dev/null 2>&1 || exit 80
done
stage=running-slot
test "$(tr -d '\n' < "$root_state")" = "$android_slot"
stage=slot-tool
test -x "$slotctl"
expected_slotctl="$(cut -d' ' -f1 /usr/sbin/rm-slotctl.sha256)"
test "$(sha256sum "$slotctl" | cut -d' ' -f1)" = "$expected_slotctl"
stage=installed-metadata
config=/etc/remarkable-android/device.env
test -f "$config"
declared_android="$(sed -n "s/^RM_ANDROID_SLOT='\([ab]\)'$/\1/p; s/^RM_ANDROID_SLOT=\([ab]\)$/\1/p" "$config" | tail -n1)"
declared_stock="$(sed -n "s/^RM_STOCK_SLOT='\([ab]\)'$/\1/p; s/^RM_STOCK_SLOT=\([ab]\)$/\1/p" "$config" | tail -n1)"
declared_stock_kernel="$(sed -n "s/^RM_STOCK_KERNEL_RELEASE='\([^']*\)'$/\1/p; s/^RM_STOCK_KERNEL_RELEASE=\([^']*\)$/\1/p" "$config" | tail -n1)"
test "$declared_android" = "$android_slot"
test "$declared_stock" = "$stock_slot"
stage=mount-stock
mkdir "$mountpoint"
mount -o ro,noload "$stock_partition" "$mountpoint"
mounted=1
stage=stock-identity
test ! -e "$mountpoint/usr/lib/remarkable-android"
actual_os="$(sed -n 's/^IMG_VERSION=//p' "$mountpoint/etc/os-release" | tr -d '\"' | tail -n1)"
test "$actual_os" = "$base_os"
stage=stock-kernel
{stock_kernel_identity}
stage=stock-display-library
quill="$mountpoint/usr/lib/plugins/scenegraph/libqsgepaper.so"
test -f "$quill"
test "$(sha256sum "$quill" | cut -d' ' -f1)" = "$quill_sha256"
umount "$mountpoint"
mounted=0
rmdir "$mountpoint"
stage=stop-android-runtime
# Reboot from a quiescent host. A live container holds the shutdown for its
# full 45-second stop timeout plus the runtime unmounts, which outlasted the
# rollback watchdog below and sent the tablet straight back into Android. A
# refusal here is not fatal: the watchdog no longer races a slow shutdown.
if systemctl -q is-active rm-android-container.service; then
    android_runtime_stopped=1
    systemctl stop rm-android-container.service >/dev/null 2>&1 || :
fi
sync
stage=selector-preparation
printf 'regular\n' > "$boot_flow_path"
printf '0\n' > "$error_path"
test "$(tr -d '\n' < "$error_path")" = 0
stage=select-stock
"$slotctl" select --device "$device" --root-state "$root_state" \
    --expected-current "$android_slot" --target "$stock_slot" --execute \
    --confirm {select_confirmation}
armed=1
stage=queue-reboot
{revert_guard}
(
    sleep {watchdog_seconds}
    rm_selector_revert_is_safe || exit 0
    if test "$(tr -d '\n' < "$root_state")" = "$android_slot"; then
        "$slotctl" restore-running --device "$device" --root-state "$root_state" \
            --expected-selected "$stock_slot" --execute --confirm {restore_confirmation}
    fi
) </dev/null >/tmp/rm-installer-stock-return-watchdog.log 2>&1 &
watchdog_pid=$!
sync
stage=request-reboot
if ! systemctl --no-block reboot; then
    exit 82
fi
armed=0
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_STOCK_REBOOT_QUEUED\n'
"#,
            device = shell_quote(&facts.mmc_device),
            root_state = shell_quote(&root_state),
            android_slot = shell_quote(android_slot.as_str()),
            stock_slot = shell_quote(stock_slot.as_str()),
            stock_partition = shell_quote(&stock_partition),
            base_os = shell_quote(&facts.os_version),
            quill_sha256 = shell_quote(&facts.quill_library_sha256),
            error_path = shell_quote(&error_path),
            boot_flow_path = shell_quote(&boot_flow_path),
            stock_fit_name = shell_quote(stock_fit_name),
            stock_kernel_identity =
                rm_android_installer_core::remote::STOCK_KERNEL_IDENTITY_SCRIPT.trim_end(),
            restore_confirmation = shell_quote(&restore_confirmation),
            select_confirmation = shell_quote(&select_confirmation),
            revert_guard = SELECTOR_REVERT_GUARD_SH,
            watchdog_seconds = STOCK_RETURN_WATCHDOG_SECONDS,
        );
        let queued = self.exec(&command).await;
        let marker_seen = queued.as_ref().is_ok_and(|output| {
            output
                .stdout
                .lines()
                .any(|line| line == "RMINSTALLER_STOCK_REBOOT_QUEUED")
        });
        if !marker_seen {
            let _ = self.clear_reboot_access().await;
            return Err(match queued {
                Err(error) => error,
                Ok(output) => {
                    let detail = output.stderr.trim();
                    if detail.is_empty() {
                        anyhow!(
                            "tablet did not confirm the stock reboot (remote status {})",
                            output.status
                        )
                    } else {
                        anyhow!(
                            "tablet did not confirm the stock reboot (remote status {}): {}",
                            output.status,
                            detail
                        )
                    }
                }
            });
        }
        if let Some(log) = &self.diagnostics {
            log.record(
                "stock_recovery_reboot_queued",
                serde_json::json!({
                    "from_slot": android_slot,
                    "to_slot": stock_slot,
                }),
            );
        }
        self.disconnect().await;

        let diagnostics = self.diagnostics.clone();
        let fresh = crate::stock_recovery::wait_for_stock_boot(
            self,
            facts,
            stock_slot,
            None,
            timeout,
            diagnostics.as_ref(),
        )
        .await?;
        if let Some(log) = diagnostics {
            log.record(
                "stock_recovery_reboot_completed",
                serde_json::json!({
                    "running_slot": stock_slot,
                    "boot_acknowledged": true,
                    "temporary_access_retained_for_recovery": true,
                }),
            );
        }
        Ok(fresh)
    }

    /// Also cover a direct connection to stock just after boot, without
    /// requiring the operator to fail a removal once before retrying it.
    pub async fn wait_for_stock_boot_acknowledgement(
        &mut self,
        facts: &rm_android_installer_core::DeviceFacts,
        timeout: std::time::Duration,
    ) -> Result<rm_android_installer_core::DeviceFacts> {
        self.wait_for_stock_boot_acknowledgement_with_progress(facts, timeout, &|| {})
            .await
    }

    /// Report real stock readiness responses without weakening the boot gates.
    pub async fn wait_for_stock_boot_acknowledgement_with_progress(
        &mut self,
        facts: &rm_android_installer_core::DeviceFacts,
        timeout: std::time::Duration,
        on_probe: &(dyn Fn() + Send + Sync),
    ) -> Result<rm_android_installer_core::DeviceFacts> {
        if facts.android_running || facts.running_slot != facts.selected_slot {
            bail!("boot stock reMarkable OS before waiting for its boot acknowledgement");
        }
        let diagnostics = self.diagnostics.clone();
        crate::stock_recovery::wait_for_stock_boot_with_progress(
            self,
            facts,
            facts.running_slot,
            Some(facts.clone()),
            timeout,
            diagnostics.as_ref(),
            Some(on_probe),
        )
        .await
    }

    async fn channel(&mut self) -> Result<Channel<Msg>> {
        Ok(self.handle.channel_open_session().await?)
    }

    /// Stage the auditable, libc-free aarch64 activity helper in volatile
    /// storage. Its exact embedded bytes are hashed after transfer before the
    /// file is made executable. `/run` and the guard cleanup own its lifetime.
    async fn stage_awake_helper(&mut self) -> Result<()> {
        let expected_sha256 = crate::digest::sha256_bytes(AWAKE_HELPER);
        let command = format!(
            r#"set -eu
base=/run/rm-android-installer-awake
helper={AWAKE_HELPER_PATH}
mkdir -p "$base"
temporary="$helper.upload.$$"
cleanup_helper_upload() {{ rm -f "$temporary"; }}
trap cleanup_helper_upload EXIT HUP INT TERM
cat > "$temporary"
actual=$(sha256sum "$temporary" | cut -d' ' -f1)
test "$actual" = "{expected_sha256}"
chmod 0700 "$temporary"
mv "$temporary" "$helper"
trap - EXIT HUP INT TERM
"#
        );
        let mut channel = self.channel().await?;
        channel.exec(true, command).await?;
        channel.data(AWAKE_HELPER).await?;
        channel.eof().await?;
        let mut status = None;
        let mut output = String::new();
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    output.push_str(&String::from_utf8_lossy(&data));
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
        if status != Some(0) {
            bail!(
                "staging the tablet activity helper failed with status {status:?}: {}",
                output.trim()
            );
        }
        Ok(())
    }

    /// Hold all stock-system sleep barriers for exactly the lifetime of this
    /// SSH connection. The activity helper resets Xochitl's separate display
    /// idle timer, `systemd-inhibit` covers the normal logind path, a named
    /// kernel wake lock covers direct suspend, and runtime-only target masks
    /// make a direct systemd sleep request fail closed. The per-connection
    /// token keeps reconnect overlap safe: the old session cannot unmask
    /// targets underneath the fresh session.
    ///
    /// No persistent setting is changed. EOF, HUP, a cable loss, or a normal
    /// disconnect runs the remote trap; `/run` and kernel wake locks are also
    /// cleared by a reboot.
    async fn acquire_sleep_inhibitor(&mut self) -> Result<()> {
        const READY: &str = "RMINSTALLER_AWAKE";

        let mut channel = self.channel().await?;
        channel.exec(true, AWAKE_GUARD_COMMAND).await?;
        let mut output = String::new();
        let wait_for_ready = async {
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { ref data } => {
                        output.push_str(&String::from_utf8_lossy(data));
                        if output.lines().any(|line| line == READY) {
                            return Ok::<(), anyhow::Error>(());
                        }
                    }
                    ChannelMsg::ExtendedData { ref data, .. } => {
                        output.push_str(&String::from_utf8_lossy(data));
                    }
                    ChannelMsg::ExitStatus { exit_status } => {
                        bail!(
                            "tablet sleep inhibitor exited with status {exit_status}: {}",
                            output.trim()
                        );
                    }
                    _ => {}
                }
            }
            bail!("tablet sleep inhibitor ended before it became active")
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), wait_for_ready)
            .await
            .context("timed out while activating the tablet sleep inhibitor")??;
        self.sleep_inhibitor = Some(AwakeGuard::start(channel));
        Ok(())
    }

    /// Run a command and collect its output.
    pub async fn exec(&mut self, command: &str) -> Result<Output> {
        self.exec_with_progress(command, &mut |_| {}).await
    }

    /// Forward known activity markers as stdout arrives, preserving the same
    /// command status, output limits and diagnostics as ordinary execution.
    pub async fn exec_with_progress(
        &mut self,
        command: &str,
        progress: &mut (dyn FnMut(&'static str) + Send),
    ) -> Result<Output> {
        let started = std::time::Instant::now();
        let command_sha256 = crate::digest::sha256_bytes(command.as_bytes());
        let delivery = if stream_exec_script(command) {
            "stdin_script"
        } else {
            "inline"
        };
        if let Some(log) = &self.diagnostics {
            // Retain evidence of a pending command even if its caller's
            // deadline cancels the future before any output is collected.
            log.record(
                "remote_command_started",
                serde_json::json!({
                    "command_sha256": command_sha256, "delivery": delivery,
                }),
            );
        }
        let result = self.exec_inner(command, progress).await;
        if let Some(log) = &self.diagnostics {
            match &result {
                Ok(output) => log.record(
                    "remote_command_finished",
                    serde_json::json!({
                        "command_sha256": command_sha256,
                        "status": output.status,
                        "delivery": delivery,
                        "duration_ms": started.elapsed().as_millis(),
                        "stdout": safe_remote_output(&output.stdout),
                        "stderr": safe_remote_output(&output.stderr),
                    }),
                ),
                Err(error) => log.record(
                    "remote_command_failed",
                    serde_json::json!({
                        "command_sha256": command_sha256,
                        "duration_ms": started.elapsed().as_millis(),
                        "error": format!("{error:#}"),
                    }),
                ),
            }
        }
        result
    }

    async fn exec_inner(
        &mut self,
        command: &str,
        progress: &mut (dyn FnMut(&'static str) + Send),
    ) -> Result<Output> {
        const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
        let mut channel = self.channel().await?;
        if stream_exec_script(command) {
            channel.exec(true, "sh -s").await?;
            channel.data(command.as_bytes()).await?;
            if !command.ends_with('\n') {
                channel.data(&b"\n"[..]).await?;
            }
            channel.eof().await?;
        } else {
            channel.exec(true, command).await?;
        }
        let mut activity = crate::command_progress::ProgressLines::default();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut status = None;
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { ref data } => {
                    if stdout
                        .len()
                        .saturating_add(stderr.len())
                        .saturating_add(data.len())
                        > MAX_CAPTURE_BYTES
                    {
                        let _ = channel.close().await;
                        bail!("remote command exceeded the {MAX_CAPTURE_BYTES} byte output limit");
                    }
                    activity.push(data, progress);
                    stdout.extend_from_slice(data);
                }
                ChannelMsg::ExtendedData { ref data, .. } => {
                    if stdout
                        .len()
                        .saturating_add(stderr.len())
                        .saturating_add(data.len())
                        > MAX_CAPTURE_BYTES
                    {
                        let _ = channel.close().await;
                        bail!("remote command exceeded the {MAX_CAPTURE_BYTES} byte output limit");
                    }
                    stderr.extend_from_slice(data);
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
        let output = Output {
            // A transport disappearing before its exit-status packet is not a
            // successful command. Treating it as status 0 could let a generic
            // state-changing step appear complete on a dropped USB link.
            status: status.ok_or_else(|| anyhow!("remote command ended without an exit status"))?,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        };
        Ok(output)
    }

    /// Stream a local file into a block device with `dd`.
    ///
    /// The partition is passed in from a plan the core crate built; this
    /// function never picks one. `conv=fsync` makes the tablet flush before dd
    /// exits, so success means the bytes reached the eMMC rather than a cache
    /// we are about to reboot away.
    pub async fn write_block_device<F>(
        &mut self,
        partition: &str,
        source: &Path,
        mut progress: F,
    ) -> Result<u64>
    where
        F: FnMut(u64, u64),
    {
        validate_root_partition(partition)?;
        let mut file = crate::digest::open_regular_file(source)?;
        let total = file.metadata().await?.len();
        let mut channel = self.channel().await?;
        channel
            .exec(
                true,
                // No status=none: that dd option is a BusyBox build-time feature and the
                // 3.27 stock userland ships without it (usage + exit 1). The end-of-copy
                // summary on stderr is harmless and is only surfaced on failure.
                format!("dd of={partition} bs=1M conv=fsync 2>/dev/null"),
            )
            .await?;

        let mut buffer = vec![0u8; 1024 * 1024];
        let mut sent = 0u64;
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            channel.data(&buffer[..read]).await?;
            sent += read as u64;
            progress(sent, total);
        }
        channel.eof().await?;

        let mut status = None;
        let mut stderr = Vec::new();
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::ExtendedData { ref data, .. } => stderr.extend_from_slice(data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
        if status.unwrap_or(1) != 0 {
            bail!(
                "writing {partition} failed: {}",
                String::from_utf8_lossy(&stderr)
            );
        }
        Ok(sent)
    }

    /// Hash the first `byte_count` bytes of a block device, on the tablet.
    /// This is the read-back that proves a write landed.
    ///
    /// `byte_count` must be MiB-aligned: the remote side reads with
    /// `dd bs=1M count=N`, and a silent truncation of a trailing partial MiB
    /// would make the comparison pass against too few bytes. Root partitions
    /// on this device are 4 GiB exactly, so the constraint costs nothing.
    pub async fn hash_block_device(
        &mut self,
        partition: &str,
        byte_count: u64,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<String> {
        validate_root_partition(partition)?;
        const MIB: u64 = 1024 * 1024;
        const CHUNK_MIB: u64 = 16;
        const MARKER: &str = "RMINSTALLER_HASH_PROGRESS ";
        if byte_count == 0 || !byte_count.is_multiple_of(MIB) {
            bail!("refusing a read-back over a non-MiB-aligned length ({byte_count} bytes)");
        }
        let total_mib = byte_count / MIB;
        let command = format!(
            r#"set -eu
fifo=/tmp/rm-installer-hash.$$
producer=
rm -f "$fifo"
mkfifo "$fifo"
cleanup_hash() {{
    status=$?
    trap - EXIT HUP INT TERM
    if test -n "$producer"; then kill "$producer" 2>/dev/null || :; fi
    rm -f "$fifo"
    exit "$status"
}}
trap cleanup_hash EXIT HUP INT TERM
(
    set -e
    offset=0
    while test "$offset" -lt {total_mib}; do
        remaining=$(({total_mib} - offset))
        count={CHUNK_MIB}
        if test "$remaining" -lt "$count"; then count=$remaining; fi
        dd if={partition} bs=1M skip="$offset" count="$count" 2>/dev/null
        offset=$((offset + count))
        printf '{MARKER}%s\n' "$offset" >&2
    done
) > "$fifo" &
producer=$!
digest="$(sha256sum < "$fifo" | cut -d' ' -f1)"
wait "$producer"
producer=
rm -f "$fifo"
trap - EXIT HUP INT TERM
printf '%s\n' "$digest"
"#
        );

        let started = std::time::Instant::now();
        let command_sha256 = crate::digest::sha256_bytes(command.as_bytes());
        let mut channel = self.channel().await?;
        channel.exec(true, command).await?;
        let mut stdout = Vec::new();
        let mut stderr_pending = Vec::new();
        let mut stderr_other = Vec::new();
        let mut status = None;
        let mut seen_mib = 0u64;

        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { ref data } => {
                    if stdout.len().saturating_add(data.len()) > 1024 {
                        let _ = channel.close().await;
                        bail!("remote hash command produced unexpected output");
                    }
                    stdout.extend_from_slice(data);
                }
                ChannelMsg::ExtendedData { ref data, .. } => {
                    stderr_pending.extend_from_slice(data);
                    while let Some(newline) = stderr_pending.iter().position(|byte| *byte == b'\n')
                    {
                        let line = stderr_pending.drain(..=newline).collect::<Vec<_>>();
                        let line = String::from_utf8_lossy(&line[..line.len() - 1]);
                        if let Some(value) = line.strip_prefix(MARKER) {
                            let offset_mib = value
                                .parse::<u64>()
                                .context("tablet returned an invalid hash-progress marker")?;
                            if offset_mib < seen_mib || offset_mib > total_mib {
                                bail!("tablet returned an out-of-range hash-progress marker");
                            }
                            seen_mib = offset_mib;
                            progress(offset_mib * MIB, byte_count);
                        } else {
                            stderr_other.extend_from_slice(line.as_bytes());
                            stderr_other.push(b'\n');
                        }
                    }
                    if stderr_pending.len().saturating_add(stderr_other.len()) > 64 * 1024 {
                        let _ = channel.close().await;
                        bail!("remote hash command exceeded its diagnostic-output limit");
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }

        if !stderr_pending.is_empty() {
            stderr_other.extend_from_slice(&stderr_pending);
        }
        let result = (|| {
            let exit = status.ok_or_else(|| anyhow!("remote hash ended without an exit status"))?;
            if exit != 0 {
                bail!(
                    "hashing {partition} failed with status {exit}: {}",
                    String::from_utf8_lossy(&stderr_other).trim()
                );
            }
            if seen_mib != total_mib {
                bail!("tablet hashed only {seen_mib} of {total_mib} MiB before reporting success");
            }
            let digest = String::from_utf8_lossy(&stdout).trim().to_string();
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                bail!("tablet returned a malformed SHA-256 digest");
            }
            Ok(digest)
        })();
        if let Some(log) = &self.diagnostics {
            match &result {
                Ok(_) => log.record(
                    "remote_hash_finished",
                    serde_json::json!({
                        "command_sha256": command_sha256,
                        "bytes": byte_count,
                        "duration_ms": started.elapsed().as_millis(),
                    }),
                ),
                Err(error) => log.record(
                    "remote_hash_failed",
                    serde_json::json!({
                        "command_sha256": command_sha256,
                        "bytes_reported": seen_mib * MIB,
                        "bytes_expected": byte_count,
                        "duration_ms": started.elapsed().as_millis(),
                        "error": format!("{error:#}"),
                    }),
                ),
            }
        }
        result
    }

    /// Clone one validated root partition directly to the other on the tablet.
    /// Chunked `dd` invocations make a 4 GiB copy observable without sending
    /// the running stock root over USB or retaining a second host image.
    pub async fn clone_block_device<F>(
        &mut self,
        source_partition: &str,
        target_partition: &str,
        byte_count: u64,
        mut progress: F,
    ) -> Result<()>
    where
        F: FnMut(u64, u64),
    {
        const MIB: u64 = 1024 * 1024;
        const CHUNK_MIB: u64 = 64;
        validate_clone_request(source_partition, target_partition, byte_count)?;
        let total_mib = byte_count / MIB;
        let mut offset_mib = 0u64;
        while offset_mib < total_mib {
            let count_mib = (total_mib - offset_mib).min(CHUNK_MIB);
            self.exec(&format!(
                "dd if={source_partition} of={target_partition} bs=1M skip={offset_mib} seek={offset_mib} count={count_mib} conv=notrunc 2>/dev/null"
            ))
            .await?
            .ok()?;
            offset_mib += count_mib;
            progress(offset_mib * MIB, byte_count);
        }
        self.exec("sync").await?.ok()?;
        Ok(())
    }

    /// Copy a block device off the tablet, hashing as it goes.
    pub async fn read_block_device<F>(
        &mut self,
        partition: &str,
        byte_count: u64,
        destination: &Path,
        mut progress: F,
    ) -> Result<String>
    where
        F: FnMut(u64, u64),
    {
        validate_root_partition(partition)?;
        let mut channel = self.channel().await?;
        channel
            .exec(true, format!("dd if={partition} bs=1M"))
            .await?;
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        if destination.exists() {
            bail!(
                "refusing to overwrite existing backup {}",
                destination.display()
            );
        }
        let partial = destination.with_file_name(format!(
            "{}.partial",
            destination
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        ));
        // A killed process may leave only this explicitly incomplete name.
        // It can never be a valid backup, so a retry may safely replace it;
        // the final, checksum-bearing destination remains non-overwriting.
        if partial.exists() {
            tokio::fs::remove_file(&partial).await.with_context(|| {
                format!("cannot remove stale partial backup {}", partial.display())
            })?;
        }
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = options.open(&partial).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600)).await?;
        }
        let result = async {
            let mut hasher = Sha256::new();
            let mut received = 0u64;
            let mut status = None;
            let mut stderr = Vec::new();
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { ref data } => {
                        file.write_all(data).await?;
                        hasher.update(data);
                        received += data.len() as u64;
                        progress(received, byte_count);
                    }
                    ChannelMsg::ExtendedData { ref data, .. } => stderr.extend_from_slice(data),
                    ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                    _ => {}
                }
            }
            file.sync_all().await?;
            if status.unwrap_or(1) != 0 {
                bail!(
                    "reading {partition} failed with status {status:?}: {}",
                    String::from_utf8_lossy(&stderr).trim()
                );
            }
            if received != byte_count {
                bail!("expected {byte_count} bytes from {partition}, received {received}");
            }
            Ok::<String, anyhow::Error>(hex::encode(hasher.finalize()))
        }
        .await;
        let digest = match result {
            Ok(digest) => digest,
            Err(error) => {
                drop(file);
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(error);
            }
        };
        drop(file);
        tokio::fs::rename(&partial, destination).await?;
        Ok(digest)
    }

    /// Remote sha256 of a file, or None when it does not exist.
    pub async fn remote_file_sha256(&mut self, path: &str) -> Result<Option<String>> {
        let output = self
            .exec(&format!(
                "test -f '{path}' && sha256sum '{path}' | cut -d' ' -f1 || echo absent"
            ))
            .await?;
        let text = output.ok()?.to_string();
        if text == "absent" {
            return Ok(None);
        }
        if text.len() != 64
            || !text
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            bail!("the tablet returned an invalid sha256 for {path}");
        }
        Ok(Some(text))
    }

    /// Upload a local file, creating parent directories, then verify its digest
    /// on the tablet before renaming it into place. An interrupted transfer
    /// therefore never looks like a complete asset.
    pub async fn upload<F>(
        &mut self,
        source: &Path,
        destination: &str,
        mode: u32,
        expected_sha256: &str,
        mut progress: F,
    ) -> Result<()>
    where
        F: FnMut(u64, u64),
    {
        let parent = Path::new(destination)
            .parent()
            .ok_or_else(|| anyhow!("destination has no directory"))?
            .to_string_lossy()
            .replace('\\', "/");
        self.exec(&format!("mkdir -p '{parent}'")).await?.ok()?;

        let mut file = crate::digest::open_regular_file(source)?;
        let total = file.metadata().await?.len();
        let mut channel = self.channel().await?;
        let temporary = format!("{destination}.partial");
        channel.exec(true, format!("cat > '{temporary}'")).await?;
        let mut buffer = vec![0u8; 512 * 1024];
        let mut sent = 0u64;
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            channel.data(&buffer[..read]).await?;
            sent += read as u64;
            progress(sent, total);
        }
        channel.eof().await?;
        let mut status = None;
        while let Some(message) = channel.wait().await {
            if let ChannelMsg::ExitStatus { exit_status } = message {
                status = Some(exit_status);
            }
        }
        if status.unwrap_or(1) != 0 {
            bail!("upload of {destination} failed with status {status:?}");
        }

        let actual = self
            .exec(&format!("sha256sum '{temporary}' | cut -d' ' -f1"))
            .await?
            .ok()?
            .to_string();
        if actual != expected_sha256 {
            self.exec(&format!("rm -f '{temporary}'")).await?;
            bail!("{destination} arrived corrupted (digest mismatch)");
        }
        self.exec(&format!(
            "chmod {mode:o} '{temporary}' && mv '{temporary}' '{destination}'"
        ))
        .await?
        .ok()?;
        Ok(())
    }

    /// Write a small file the installer generated itself (a checksum list, a
    /// rendered `device.env`). Verified by digest on arrival exactly as an
    /// uploaded artifact is, then moved into place.
    pub async fn write_remote_file(
        &mut self,
        destination: &str,
        contents: &[u8],
        mode: u32,
    ) -> Result<()> {
        let expected = crate::digest::sha256_bytes(contents);
        let temporary = format!("{destination}.partial");
        let mut channel = self.channel().await?;
        channel.exec(true, format!("cat > '{temporary}'")).await?;
        channel.data(contents).await?;
        channel.eof().await?;
        let mut status = None;
        while let Some(message) = channel.wait().await {
            if let ChannelMsg::ExitStatus { exit_status } = message {
                status = Some(exit_status);
            }
        }
        if status.unwrap_or(1) != 0 {
            bail!("writing {destination} failed with status {status:?}");
        }
        let actual = self
            .exec(&format!("sha256sum '{temporary}' | cut -d' ' -f1"))
            .await?
            .ok()?
            .to_string();
        if actual != expected {
            self.exec(&format!("rm -f '{temporary}'")).await?;
            bail!("{destination} arrived corrupted (digest mismatch)");
        }
        self.exec(&format!(
            "chmod {mode:o} '{temporary}' && mv '{temporary}' '{destination}'"
        ))
        .await?
        .ok()?;
        Ok(())
    }

    pub async fn path_exists(&mut self, path: &str) -> Result<bool> {
        Ok(self
            .exec(&format!("test -e '{path}' && echo yes || echo no"))
            .await?
            .stdout
            .trim()
            == "yes")
    }

    pub async fn disconnect(&mut self) {
        // Cancellation sends EOF to the helper and releases every volatile
        // remote guard through the parent shell's trap.
        if let Some(guard) = self.sleep_inhibitor.take() {
            guard.shutdown().await;
        }
        let _ = self
            .handle
            .disconnect(Disconnect::ByApplication, "done", "en")
            .await;
    }
}

#[async_trait::async_trait]
impl DeviceTransport for Device {
    async fn exec(&mut self, command: &str) -> Result<Output> {
        Device::exec(self, command).await
    }

    async fn exec_with_progress(
        &mut self,
        command: &str,
        progress: &mut (dyn FnMut(&'static str) + Send),
    ) -> Result<Output> {
        Device::exec_with_progress(self, command, progress).await
    }

    async fn write_block_device(
        &mut self,
        partition: &str,
        source: &Path,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64> {
        Device::write_block_device(self, partition, source, progress).await
    }

    async fn hash_block_device(
        &mut self,
        partition: &str,
        byte_count: u64,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<String> {
        Device::hash_block_device(self, partition, byte_count, progress).await
    }

    async fn clone_block_device(
        &mut self,
        source_partition: &str,
        target_partition: &str,
        byte_count: u64,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<()> {
        Device::clone_block_device(
            self,
            source_partition,
            target_partition,
            byte_count,
            progress,
        )
        .await
    }

    async fn read_block_device(
        &mut self,
        partition: &str,
        byte_count: u64,
        destination: &Path,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<String> {
        Device::read_block_device(self, partition, byte_count, destination, progress).await
    }

    async fn remote_file_sha256(&mut self, path: &str) -> Result<Option<String>> {
        Device::remote_file_sha256(self, path).await
    }

    async fn upload(
        &mut self,
        source: &Path,
        destination: &str,
        mode: u32,
        expected_sha256: &str,
        progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<()> {
        Device::upload(self, source, destination, mode, expected_sha256, progress).await
    }

    async fn write_remote_file(
        &mut self,
        destination: &str,
        contents: &[u8],
        mode: u32,
    ) -> Result<()> {
        Device::write_remote_file(self, destination, contents, mode).await
    }

    async fn prepare_reboot_access(&mut self) -> Result<()> {
        Device::prepare_reboot_access(self).await
    }

    async fn clear_reboot_access(&mut self) -> Result<()> {
        Device::clear_reboot_access(self).await
    }

    async fn reconnect(&mut self) -> Result<()> {
        Device::reconnect(self).await
    }

    async fn disconnect(&mut self) {
        Device::disconnect(self).await;
    }
}

#[async_trait::async_trait]
impl crate::stock_recovery::StockBootProbe for Device {
    async fn stock_inventory(&mut self) -> Result<rm_android_installer_core::DeviceFacts> {
        self.reconnect().await?;
        let output = self
            .exec(rm_android_installer_core::INVENTORY_SCRIPT)
            .await?;
        rm_android_installer_core::DeviceFacts::parse(output.ok()?)
            .map_err(|error| anyhow!(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        stream_exec_script, validate_clone_request, validate_root_partition, AWAKE_GUARD_COMMAND,
        AWAKE_HEARTBEAT, AWAKE_HEARTBEAT_ACK, AWAKE_HEARTBEAT_INTERVAL, AWAKE_HEARTBEAT_TIMEOUT,
        AWAKE_HELPER, MAX_INLINE_EXEC_BYTES, SELECTOR_REVERT_GUARD_SH,
    };

    /// Run the real rollback guard against a stubbed `systemctl`. Returns true
    /// when the guard would allow the armed stock selector to be reverted.
    fn guard_allows_revert(state: Option<&str>, jobs: &str) -> bool {
        let directory = tempfile::tempdir().expect("temporary directory");
        let mut path = directory.path().display().to_string();
        if let Some(state) = state {
            let stub = directory.path().join("systemctl");
            std::fs::write(
                &stub,
                format!(
                    "#!/bin/sh\ncase \"$1\" in\n  is-system-running) printf '%s\\n' '{state}' ;;\n  list-jobs) printf '%s\\n' '{jobs}' ;;\nesac\n"
                ),
            )
            .expect("write systemctl stub");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
                    .expect("stub must be executable");
            }
            // grep is only reachable on the paths that get past the state check.
            path.push_str(":/usr/bin:/bin");
        }
        std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                "{SELECTOR_REVERT_GUARD_SH}\nrm_selector_revert_is_safe"
            ))
            .env("PATH", path)
            .output()
            .expect("run the rollback guard")
            .status
            .success()
    }

    #[test]
    fn the_rollback_guard_only_reverts_a_live_system_with_no_shutdown_queued() {
        assert!(
            guard_allows_revert(Some("running"), "No jobs running."),
            "a healthy idle system must still be able to undo a stranded selector"
        );
        assert!(guard_allows_revert(Some("degraded"), "No jobs running."));
        assert!(
            !guard_allows_revert(Some("stopping"), "No jobs running."),
            "a shutdown already under way must never lose the armed stock selector"
        );
        assert!(
            !guard_allows_revert(Some("running"), "1 reboot.target start running"),
            "a queued reboot job must never lose the armed stock selector"
        );
        assert!(
            !guard_allows_revert(Some("running"), "4 shutdown.target start waiting"),
            "a queued shutdown job must never lose the armed stock selector"
        );
        assert!(
            !guard_allows_revert(None, ""),
            "an unreachable systemd means the bus is already gone; keep the selector"
        );
    }

    #[test]
    fn long_reviewed_scripts_stream_over_stdin_for_dropbear_compatibility() {
        assert!(rm_android_installer_core::INVENTORY_SCRIPT.len() > MAX_INLINE_EXEC_BYTES);
        assert!(stream_exec_script(
            rm_android_installer_core::INVENTORY_SCRIPT
        ));
        assert!(!stream_exec_script("printf 'ok\\n'"));
        assert!(!stream_exec_script(&"x".repeat(MAX_INLINE_EXEC_BYTES)));
        assert!(stream_exec_script(&"x".repeat(MAX_INLINE_EXEC_BYTES + 1)));
    }

    #[test]
    fn tablet_awake_helper_is_a_small_embedded_aarch64_elf() {
        assert_eq!(&AWAKE_HELPER[..4], b"\x7fELF");
        assert_eq!(AWAKE_HELPER[4], 2, "helper must be a 64-bit ELF");
        assert_eq!(
            u16::from_le_bytes([AWAKE_HELPER[18], AWAKE_HELPER[19]]),
            183,
            "helper must target aarch64"
        );
        assert!(
            AWAKE_HELPER.len() < 16 * 1024,
            "the no-libc input helper unexpectedly grew"
        );
    }

    #[test]
    fn tablet_awake_guard_has_an_acknowledged_thirty_second_activity_contract() {
        assert_eq!(AWAKE_HEARTBEAT_INTERVAL.as_secs(), 30);
        assert_eq!(AWAKE_HEARTBEAT_TIMEOUT.as_secs(), 600);
        assert_eq!(AWAKE_HEARTBEAT, "RMINSTALLER_PULSE\n");
        assert_eq!(AWAKE_HEARTBEAT_ACK, "RMINSTALLER_AWAKE_PULSE");
        for required in [
            "modprobe uinput",
            "test -c /dev/uinput",
            "systemd-inhibit --what=idle:sleep",
            "/sys/power/wake_lock",
            "systemctl mask --runtime",
        ] {
            assert!(
                AWAKE_GUARD_COMMAND.contains(required),
                "awake guard omitted {required}"
            );
        }
        assert!(!AWAKE_GUARD_COMMAND.contains("--now"));
        assert!(!AWAKE_GUARD_COMMAND.contains("/home/root/.config"));
    }

    #[test]
    fn raw_block_transport_accepts_only_the_two_paper_pro_root_partitions() {
        assert!(validate_root_partition("/dev/mmcblk0p2").is_ok());
        assert!(validate_root_partition("/dev/mmcblk0p3").is_ok());
        for forbidden in [
            "/dev/mmcblk0p1",
            "/dev/mmcblk0p5",
            "/dev/mmcblk0boot0",
            "/dev/mmcblk0p2; reboot",
        ] {
            assert!(validate_root_partition(forbidden).is_err(), "{forbidden}");
        }
    }

    #[test]
    fn root_clone_requires_distinct_valid_partitions_and_an_exact_mib_length() {
        assert!(
            validate_clone_request("/dev/mmcblk0p3", "/dev/mmcblk0p2", 4 * 1024 * 1024 * 1024,)
                .is_ok()
        );
        assert!(validate_clone_request("/dev/mmcblk0p2", "/dev/mmcblk0p2", 1024 * 1024).is_err());
        assert!(validate_clone_request("/dev/mmcblk0p3", "/dev/mmcblk0p1", 1024 * 1024).is_err());
        assert!(validate_clone_request("/dev/mmcblk0p3", "/dev/mmcblk0p2", 0).is_err());
        assert!(validate_clone_request("/dev/mmcblk0p3", "/dev/mmcblk0p2", 1024).is_err());
    }
}
