# Using the reMarkable Android installer

The desktop installer supports the reMarkable Paper Pro and Paper Pro Move on
the exact stock OS/kernel/display-library tuple in signed release metadata. It
detects the hardware family and accepts only that device's payload. Native
packages are provided for Windows x86-64, Intel/Apple-Silicon macOS, and Linux
x86-64. Use the exact stock baseline listed in the current signed catalog. Do not bypass a model, ABI,
slot, mount, battery, storage or command-inventory refusal.

The installer reads one stable signed release catalog. It automatically picks
the newest catalog entry whose device, stock version, kernel and display
library exactly match the connected tablet. Payload folders and future stock
versions are selected from authenticated catalog URLs; installing a newly
published compatible port does not require downloading a newer installer.
The stock-PIN-capable port is an exception: use its matching installer, which
also removes the conflicting stock sync boot links from the Android slot.
Older installers do not perform that preparation, even when they can download
the new payload.

A port can be published for several stock versions at the same time. Each one
is its own catalog entry, so a tablet that stays on an older supported stock
version keeps installing and updating Android, and a tablet on a newer one
receives the payload built for it. Nothing has to be chosen by hand. An
installer that predates the current catalog format reports **Update the
installer** instead of guessing.

The installer fetches the public catalog and artifacts directly over HTTPS.
No package account or download credential is needed.

The package web host is not a trust anchor. The installer carries the release
public key and authenticates a signed catalog sequence and expiry before using
the catalog's exact artifact sizes and SHA-256 values. It ignores checksum
sidecars next to downloads, refuses redirected cache entries such as symbolic
links and Windows reparse points, re-hashes cached and newly downloaded files,
and checks the received copy again on the tablet. Replacing both a payload and
its hosted `.sha256` file therefore still fails verification. The client also
remembers the highest catalog sequence it has accepted and refuses rollback;
cross-process locking prevents two installer windows from racing that sequence
or the first trusted tablet SSH identity.
A compromised host can make downloads unavailable, but cannot create a payload
the existing installer will accept without the offline release private key.

## Production and test builds

Normal installers are compiled with `distribution_mode: "production"`. They do
not show a **TEST** badge and accept only release entries whose installation
files share an ordinary directory without a `-test` suffix. They do not run the
additional test-directory availability probe. A production installer still
needs a valid signed catalog; this is not an unrestricted offline-install mode.

Removing a production directory does not reliably revoke already cached files.
Operators manage publication with newer signed catalogs and catalog expiry,
not the test-directory withdrawal mechanism. Both modes retain signature
thresholds, exact sizes/hashes, anti-rollback, device/stock-ABI matching,
backups, consent and recovery safeguards. Android remains the same release-key
`user` build; this switch neither enables debugging nor certifies stability.
Desktop code signing is separate: it does not add Windows Authenticode or
macOS Developer ID/notarization.

Explicit test-period installers show **TEST** beside their build identity. They accept
only runtime files from directories ending in `-test`. An explicit signed test
entry is used when available; otherwise the test installer derives the sibling
test directory from an authenticated production entry while retaining every
signed filename, size, and SHA-256. It verifies a small signed file directly
from that directory each time the release list is loaded, and again before an
installation starts, even if installation payloads were cached
previously. The project owner can withdraw a test release by removing that
server directory. A withdrawn test release can no longer be installed. Booting
an existing supported installation uses the installer's embedded verification
data and remains available offline, as do stock return and recovery.


## When the stock OS does not match

Android installation requires the exact stock OS, kernel and display driver
named by a published release. If a newer supported stock base exists, choose
**Show manual update instructions** to review the required version and tablet
steps. When more than one newer base is supported, the instructions name the
newest, because that is the version the tablet's own updater offers. **Re-enable stock updates** only removes the updater blocks; it does not
download firmware, install an OS or open a prompt on the tablet.

After preparation, the manual instructions remain on screen:

1. On the tablet, open **Settings > General > Software** and check for updates.
2. Install only if the offered version exactly matches the version shown by
   this installer. If another version or no update is offered, stop and wait
   for a compatible Android release.
3. Keep the tablet powered during the update. A stock update replaces Android
   in the inactive slot if it is installed there.
4. Restart and unlock the tablet, then choose **Reconnect and check version**.
   Reconnect normally; Android installation stays blocked until the observed
   stock OS, kernel and display driver match a published release.

The manual steps are not counted as completed by the preparation progress bar.
If stock is newer than every published base, or its version cannot be ordered,
the installer does not offer this update action. It cannot downgrade or
reinstall stock firmware. A matching version number with a different kernel
or display driver also remains blocked.

## Before installation

- Enable the vendor's developer mode and complete the normal notebook/document
  backup or sync first; enabling developer mode may erase local data.
- Use a reliable USB data cable, stable computer power and at least 50% tablet
  battery or active charging.
- Keep stock running with no update in progress.
- Choose a durable folder with at least 6 GiB free for this run's stock backup,
  the shared verified release downloads, and safety headroom.
- Verify the published SHA-256. Windows is distributed as a portable EXE rather
  than a setup package; it requires Microsoft Edge WebView2 Runtime, which
  current Windows 10 and Windows 11 installations normally include. The EXE is
  intentionally unsigned and may show Unknown publisher or SmartScreen warnings. On macOS,
  verify the Developer ID signature and notarization before opening the DMG.

The installer never reads notebooks, documents, accounts, Wi-Fi credentials,
SSH private keys or device certificates. System software installation still
carries data-loss risk, so user data must be protected independently.

## Stock passcode before Android

With a PIN-capable Android payload, leave the reMarkable passcode enabled if
you want to use it. At cold boot, enter it only on the tablet's original stock
passcode pad. The port waits for stock encrypted-home unlock, then shows
Starting Android and continues. Never enter that passcode into the installer;
the installer asks only for the separate developer SSH password.

The installer removes only stock sync's automatic boot links on the disposable
Android slot. It does not mask or remove the sync service: normal stock UI
sessions still start sync. The untouched recovery stock slot is not changed.
Incorrect or unentered passcodes do not release the Android startup gate.
This storage unlock is not an Android screen lock for same-boot session switches.

## Corresponding source

After the signed release list is loaded, the release-selection screen includes
a small **Download the Android source** link. The archive is published at a
public HTTPS endpoint. Its URL, size, and SHA-256 are authenticated by the same signed
release index as the runtime payloads, but it is not downloaded during a normal
installation.

## Choose a tablet action after login

After SSH login, the **Tablet actions** screen shows the connected model and
active system. It opens before downloading the release catalog.

- **Boot stock** restarts into the original reMarkable OS slot, preserving
  Android and app data. Save your work and confirm the restart. This is different
  from opening reMarkable on the Android slot. When stock is already running,
  the option is disabled with an explanation.
- **Boot Android** verifies the installed release, then uses the existing
  boot-only confirmation and health checks to launch it without reinstalling.
  This requires matching verification data embedded in the installer, not a
  catalog download. If the Android
  slot is already active, return to stock first to use this restart path.
- **Install Android** opens the compatibility checks and installation workflow.
  When Android is already installed, the card and button instead say
  **Reinstall or Update Android**. The label refreshes with the tablet status.
  If the Android slot is active, it first offers a confirmed restart into stock.
- **Uninstall Android** opens recovery with uninstall selected. Android app data
  is retained by default. Review and confirm the plan before anything is removed.

Boot Android and uninstall are disabled when Android is not detected. An
interrupted installation offers recovery and blocks normal installation and
Android boot. **Refresh tablet status** reads the tablet again. **Back to tablet
actions** lets you select a different operation before starting it. Stock boot
and recovery remain available when the release catalog cannot be downloaded.

## Install Android

1. Verify the downloaded installer as described above and start it. Read
   **Before you start**; expand **What data is shared?** for the full notice.
2. Connect the powered-on tablet by USB and enter its developer SSH password.
   Select the single acceptance for the device risks and included usage counts,
   then choose **Connect**. The password stays in memory and is redacted from
   diagnostics.
3. Choose **Install Android** on the tablet action screen, then resolve every
   preflight refusal rather than working around it.
4. Choose the parent folder that will hold the shared verified downloads and
   this run's unique backup and diagnostic-log directories. The installer will
   not continue to Review until a folder is selected.
5. Review the complete operation, accept the separate device-write notice and
   enter the exact generated confirmation token.

   If the tablet still holds Android apps and data from an earlier
   installation, they are kept. The installer checks that storage first,
   before any download or system write. Storage that was not closed properly,
   for example after a power loss or after the tablet fell back to the
   reMarkable system while Android was asleep, is repaired automatically, the
   same way Android repairs it at every start. Only storage that cannot be
   repaired stops the installation, with the tablet otherwise unchanged. In
   that case, or whenever you prefer a clean start, select **Start with fresh
   Android storage** before Review. That permanently deletes those Android
   apps and data, shows its own confirmation token, and never touches
   reMarkable notebooks or documents. On the command line the same choice is
   `--delete-android-data`.
6. Keep the cable and power connected until completion. Keep the computer on
   external power, leave any laptop lid open, and do not select Sleep,
   Hibernate, or Shut down. Except under WSL (see below), the installer acquires a temporary host sleep
   inhibitor before executing any plan (including downloads and backups),
   reviewing recovery, or restarting into stock for recovery. It releases the
   inhibitor when that operation, including its final status refresh, finishes,
   fails, or is cancelled; exiting the
   process also releases the OS resource. Your display may still turn off or
   lock, and no persistent power setting is changed.

   Windows uses handle-scoped system/execution power requests, macOS uses an
   IOKit idle-system-sleep assertion, and native Linux uses a logind sleep inhibitor
   file descriptor. Native Linux requires a working system D-Bus/logind service that
   permits this request. If acquiring protection fails or takes more than ten
   seconds, the operation is not started; the active diagnostic log records
   the reason. There is no silent fallback that proceeds without protection.

   **WSL exception:** automatic computer-sleep protection is deliberately
   disabled when the Linux kernel identifies Windows Subsystem for Linux.
   The installer displays a persistent WSL warning and continues without
   requesting a logind inhibitor or launching any Windows helper. Windows
   interoperability is not required. You must disable automatic sleep in
   Windows yourself and keep the computer awake, plugged in and its lid open
   throughout installation, backup, recovery and reboot, including the final
   status check. Diagnostics record `host_sleep_inhibitor_skipped` with
   `reason: wsl_detected` and `automatic_protection: false`; they do not
   claim protection was acquired. No Windows power settings are changed.
   Tablet-side awake protection and all installation safety checks remain
   unchanged.

   These OS requests are not protection against explicit sleep, a closed lid,
   critical battery, forced shutdown, or an administrator power-policy
   override. In particular, Windows Modern Standby on battery can terminate
   power requests after its sleep-policy grace period. External power remains
   required. The diagnostics record `host_sleep_inhibitor_requested`,
   `host_sleep_inhibitor_active`, `host_sleep_inhibitor_failed`, and
   `host_sleep_inhibitor_released` as applicable.

   Separately, while the installer is
   connected it sends an acknowledged `KEY_WAKEUP` activity pulse every 30
   seconds and holds a non-persistent logind inhibitor, kernel wake lock,
   runtime sleep-target masks, and SSH keepalives. The activity pulse is not a
   touch, pen, or power-button event; it resets stock Xochitl's independent
   display-idle timer. These protections remain active during host-side
   downloads and inside long backup and hash steps, not only between them.
   Closing the installer, losing the cable, or rebooting removes the volatile
   helper and releases the guards automatically.
7. Confirm Android starts. A normal restart or complete power-off returns to
   Android without a system-selection screen.
8. Preserve the selected workspace, especially the exact
   `runs/install-<unique-id>/backup/` set, until recovery is no longer needed.

The run screen shows the complete stage list, the current stage and operation,
a current-stage percentage whenever byte progress is measurable, and a
weighted overall percentage, elapsed time and monitoring status. Commands stream
named activities as they happen, including stock-interface shutdown, updater
reset/stop, storage flushes and installed-image verification. While work is
pending, a scoped activity update arrives every two seconds. It shows how long
the current task has been waiting without advancing the completion percentage.
Unmeasured work has an activity indicator; measurable transfers retain byte
progress. Reduced-motion settings disable the animation. Completed rows are
recovered from snapshots even if an intermediate event was missed.
Each operation has an independent progress
identity, so a previous uninstall cannot overwrite a new install's display.
Progress stays below 100% until the backend returns the verified operation
result. After all required checks pass, the installer refreshes tablet details
with a 30-second total budget: one 15-second attempt, followed if needed by one
15-second attempt using a fresh, host-key-verified SSH connection. Computer
sleep protection remains active throughout this refresh on native systems;
under WSL, keep Windows awake manually until it finishes.

If only that additional refresh fails, the Finish screen still shows the
completed operation at 100%, with a separate status warning. Android's health
check and temporary-key cleanup must have succeeded before an Android boot is
reported as verified. A working tablet does not need reflashing or restoration
because of this warning. The installer clears its stale connection and device
facts; reconnect before reviewing another operation. Failures during the
actual operation or its required checks still stop the run and offer Recovery.
A quiet stage or unavailable monitor shows a warning, not a claim that writes
have stopped. Keep USB connected and inspect the active log if progress remains
quiet.

During network transfers the installer shows the
measured download speed. The overall value is based on completed safety stages
and known byte passes (downloads, backup, verification and slot writes), not a
speculative time estimate. If the internet connection drops, the current
download pauses, retains its completed bytes, and retries automatically with a
bounded delay. A capable server resumes at the retained byte; a server that
cannot resume safely restarts only that file. In either case the file remains
unusable until its signed size and SHA-256 verify. Closing the window during an
active operation opens a warning that explains the inactive slot may be left
unfinished. Only confirming **Close and cancel** signals the plan to stop and
removes the incomplete transfer. If a root mutation had started, reopen the
installer and follow its Recovery flow.

The two whole-root comparisons report every completed 16 MiB read from the
tablet. Their percentage therefore advances from actual bytes hashed on each
partition; it is not simulated and does not jump merely because time passed.

The filesystem-repair step applies only to the backed-up inactive clone. The
active stock root is never remounted or written. The installer reads the whole
inactive root back before selecting it.

## Boot an existing installation

When stock is running and Android is detected, **Boot Android** verifies the
existing installation using metadata embedded in this signed installer. It does
not fetch the release catalog, download packages, reinstall Android, or require
an old download cache. The Android host is mounted read-only; its files, runtime
layers, data image, device mapping and A/B state are checked before boot changes.
The verified installed slot tool is copied into RAM and used to select Android's
slot (B when stock is on A), reboot, and confirm Android starts healthy.
The review and progress screens show **Verify installed Android**, **Prepare a
safe restart** (only when needed), and **Start Android**. Install-only navigation
steps are hidden. The full signed Android audit runs once, before any stock
policy change. If preparation is needed, the installer re-reads tablet identity,
slot mapping and safety gates afterwards; the boot transaction rechecks its slot
tool before selection. Already-prepared tablets skip that preparation and its
extra inventory. An idle, blocked updater is kept stopped, not restarted just
for a status reset. Preparation never writes the Android root or runtime layers.

Unknown, modified or unsupported installations are refused before selecting a
slot. If this installer has no matching offline profile, use an installer that
supports the installed release. Boot never falls back to downloading or installing.
Choose **Reinstall or Update Android** separately when you want to replace it.

Offline profiles are generated with the `build_boot_profiles` runtime example
from authenticated historical catalogs and checksum-verified local host payloads.
They are compiled from `config/boot-profiles.json` and covered by the installer's
release signatures. They authorize verification and boot only. Fresh
installations still require a current authenticated catalog and the normal
download checks.

## Interrupted installation and recovery

If an inactive-root mutation began, the installer stores an owner-only journal
and offers Recovery on the next start. A new install is blocked until recovery
has completed.

- Do not issue manual slot, partition, fastboot or recovery writes.
- Keep the selected workspace and the installer state directory unchanged.
- Leave the tablet on stock when possible and reopen the installer.
- The dedicated Android **Switch to reMarkable** action is a same-slot session
  switch, not a stock-slot boot. For a failed run made by an older installer,
  use it to reach reMarkable Settings, enter the SSH password shown there, and
  reconnect. The switcher itself never changes slots. Recovery will offer
  **Boot untouched stock slot**. That installer action
  verifies the other slot read-only as genuine stock—including its matching
  signed device-specific kernel image/module pair—boots it with the audited selector transaction,
  reconnects, waits for stock to acknowledge a healthy boot, and only then
  enables recovery. SSH may become available before that acknowledgement.
  The installer polls the stock boot counter without clearing it and stops
  with a timeout if stock never becomes ready. This also applies when you
  connect directly to stock immediately after a reboot. New installations retain
  the original stock kernel identity for an exact metadata comparison.
  Shutting down Android and returning to stock can take several minutes; the
  tablet screen may stay unchanged during shutdown. Keep USB connected and the
  installer open until stock is confirmed ready. The controlled shutdown lets
  Android data be flushed and its filesystems unmounted before rebooting.
- Before creating a recovery plan, the installer reconnects and reads the
  tablet again. Expected changes made by the interrupted installer are allowed,
  while a different tablet, stock OS, or inactive target slot is refused.
- Review immediately shows a loading indicator, the current check, elapsed time,
  and the age of the last backend activity. Recovery options stay locked during
  the review. A warning appears after 30 seconds without activity, or after
  15 seconds without a monitoring response. Stock boot checks can take up to two
  minutes; the complete review times out after three minutes. If the desktop
  connection also stops responding, the window stops waiting after a short
  additional grace period. No restore or uninstall starts without confirming
  the resulting plan. A stopped review must be run again; late results are ignored.
- Recovery automatically selects the exact run's recorded `backup/` folder
  when it is still available. If it was moved, Recovery asks for its current
  location. It verifies the device binding, image size, and checksum, restores
  only the inactive root, then reads it back in full. It does not need the
  release server and does not search the computer for other backups.

For new installs, the installer does not depend on the stock password across
the Android reboot. It generates a one-time Ed25519 key in memory, stages only
the restricted public entry for the final boot/health boundary, and removes it
after success. No shared installer key exists and the private key is never
written to the backup folder, application data, diagnostics, or tablet.

Uninstall instead clones the untouched running stock root directly to the
inactive slot, verifies both complete roots match, removes installer-owned runtime/policy files and
restores the prior automatic-update preference. Android app data is retained
unless the separate irreversible deletion option is selected.
Cleanup uses the tablet's recorded runtime channel (Paper Pro: `android13`;
Move: `android13-chiappa`), including retained data from an earlier uninstall.
Conflicting records, symlinked paths and still-mounted runtime images are
refused. When data deletion is selected, the installer verifies that the
userdata image and its partial file are absent before reporting success.
This is file removal, not a forensic secure erase of flash storage.

Removing the desktop application does not uninstall Android.

## Diagnostics and reporting

Every session writes a new local redacted JSONL log. After the installation
workspace is selected it lives under that unique run's `logs/` folder; nothing
is uploaded automatically. Use **Open active log** to inspect it in place or
**Save a copy…** to export it, then share it manually only when you choose. Do
not publish credentials, a full eMMC CID, backup image/inventory, documents or
account/network data.

For a non-sensitive failure report, include installer version/commit, signed
release ID, host operating-system version and architecture, stock version, the
visible phase and error, and the tablet's current stock/Android state. Use
private vulnerability reporting for unsafe writes, credential exposure,
signature bypass or recovery defects.

See the [privacy notice](../PRIVACY.md) and [security policy](../SECURITY.md)
for the complete data and reporting boundaries.

## Usage counts and service data

Boot verification works offline; enabled usage reports are best effort and do
not block boot when the server cannot be reached.

The first page explains the device risks and usage counts before connecting.
The single, initially unchecked acceptance covers both. Counts are always
enabled, with no separate sharing switch. The CLI's `--acknowledge-risk` accepts
the same notice. Counts cover installation outcomes, completed build downloads/installations
and verified slot switches/Android launches, without user/tablet identifiers or
diagnostic logs. Downloads and counts use the same server. Only aggregate totals
and technical data needed to deliver, secure and troubleshoot the service are
retained. See [the privacy notice](../PRIVACY.md).
