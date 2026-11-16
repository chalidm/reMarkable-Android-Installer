// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! The exact remote operation behind every plan step.

use crate::facts::Slot;
use crate::plan::Step;
use serde::{Deserialize, Serialize};

pub const SLOTCTL_REMOTE_PATH: &str = "/tmp/rm-slotctl";
/// Composition inputs are staged in tmpfs. Nothing here survives a reboot, and
/// none of it is written to a partition.
pub const PAYLOAD_REMOTE_PATH: &str = "/tmp/rm-installer-payload.tar";
pub const PAYLOAD_MANIFEST_REMOTE_PATH: &str = "/tmp/rm-installer-payload.sha256";
pub const PAYLOAD_PERMISSIONS_REMOTE_PATH: &str = "/tmp/rm-installer-payload.permissions";

// Check metadata independently of content hashes. In particular, unpacking a
// root-only './' tar entry must never silently disable unprivileged services.
pub const VERIFY_PAYLOAD_PERMISSIONS_SCRIPT: &str = r#"
verify_payload_permissions() {
    permission_root="$1"
    permission_manifest="$2"
    test -s "$permission_manifest" || return 1
    for relative in . usr usr/bin usr/sbin usr/lib etc var var/lib; do
        test ! -L "$permission_root/$relative" || return 1
        test -d "$permission_root/$relative" || return 1
        test "$(stat -c '%a:%u:%g' "$permission_root/$relative")" = 755:0:0 || return 1
    done
    while read -r mode kind relative; do
        case "$mode:$kind" in 755:d|444:f|644:f|555:f|755:f) ;; *) return 1 ;; esac
        case "$relative" in ''|/*|..|../*|*/../*|*/..|*[!A-Za-z0-9_./+-]*) return 1 ;; esac
        path="$permission_root/$relative"
        test ! -L "$path" || return 1
        case "$kind" in d) test -d "$path" || return 1 ;; f) test -f "$path" || return 1 ;; esac
        test "$(stat -c '%a:%u:%g' "$path")" = "$mode:0:0" || return 1
    done < "$permission_manifest"
}
"#;
pub const BOOT_WRITERS_REMOTE_PATH: &str = "/tmp/rm-installer-boot-writers.sha256";
pub const DEVICE_ENV_REMOTE_PATH: &str = "/tmp/rm-installer-device.env";
pub const REBOOT_QUEUED_MARKER: &str = "RMINSTALLER_REBOOT_QUEUED";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteOp {
    Exec {
        command: String,
    },
    StreamToBlockDevice {
        partition: String,
        expect_bytes: u64,
    },
    CloneBlockDevice {
        source_partition: String,
        target_partition: String,
        byte_count: u64,
    },
    CompareBlockDevices {
        source_partition: String,
        target_partition: String,
        byte_count: u64,
    },
    HashBlockDevice {
        partition: String,
        byte_count: u64,
    },
    UploadFile {
        destination: String,
        mode: u32,
    },
    ReadBlockDevice {
        partition: String,
        byte_count: u64,
    },
    Local,
}

impl RemoteOp {
    pub fn writes_device_state(&self) -> bool {
        match self {
            RemoteOp::StreamToBlockDevice { .. }
            | RemoteOp::CloneBlockDevice { .. }
            | RemoteOp::UploadFile { .. } => true,
            RemoteOp::Exec { command } => {
                command.contains("rm-slotctl select")
                    || command.contains("AutoUpdate=false")
                    || command.contains("systemctl mask")
                    || command.contains("systemctl unmask")
                    || command.contains("RMINSTALLER_FILESYSTEM_NORMALIZED")
                    || command.contains("RMINSTALLER_ROOT_COMPOSED")
                    || command.contains("RMINSTALLER_STORAGE_CREATED")
                    || command.contains("RMINSTALLER_RUNTIME_REMOVED")
                    || command.contains("RMINSTALLER_STOCK_POLICY_RESTORED")
            }
            _ => false,
        }
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Audited stock preparation from `deployment/rmdeploy.py`. It refuses every
/// OTA state except idle/pending-reboot, uses the vendor D-Bus reset first,
/// persists the Xochitl/Xovi guards, and verifies all runtime masks.
const PREPARE_STOCK_SCRIPT: &str = r#"set -eu
prepare_stage() {
    printf 'RMPREPARE_STOCK_STAGE=%s\n' "$1"
}
prepare_stage boot_state
root_state="$1"
mmc_device="$2"
stock_slot="$3"
lpgpr_dir="$(dirname "$root_state")"
boot_part_path="/sys/class/block/${mmc_device#/dev/}/device/boot_part"
case "$stock_slot" in a) stock_boot_part=1 ;; b) stock_boot_part=2 ;; *) exit 40 ;; esac
test "$(tr -d '\n' < "$root_state")" = "$stock_slot"
test "$(tr -d '\n' < "$boot_part_path")" = "$stock_boot_part"
test "$(tr -d '\n' < "$lpgpr_dir/swu_applied")" = 0
initial_swu_status="$(tr -d '\n' < "$lpgpr_dir/swu_status")"
case "$initial_swu_status" in 0|1) ;; *) exit 43 ;; esac
prepare_stage required_commands
for command in awk busctl chmod cp dirname grep mkdir mv readlink rm sed sync systemctl tail; do
    command -v "$command" >/dev/null 2>&1 || exit 41
done
auto_config=/home/root/.config/remarkable/xochitl.conf
auto_backup="${auto_config}.pre-remarkable-android"
auto_partial="${auto_config}.remarkable-android.partial"
xochitl_stopped=0
updater_guard_needed=0
cleanup_prepare() {
    prepare_status=$?
    trap - EXIT HUP INT TERM
    rm -f "$auto_partial"
    if test "$updater_guard_needed" = 1; then
        systemctl mask --runtime update-engine.service swupdate.service swupdate.socket rm-apply-ota.service >/dev/null 2>&1 || :
        systemctl stop update-engine.service swupdate.service swupdate.socket rm-apply-ota.service >/dev/null 2>&1 || :
    fi
    if test "$xochitl_stopped" = 1; then systemctl start xochitl.service || :; fi
    exit "$prepare_status"
}
trap cleanup_prepare EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
prepare_stage backup_stock_settings
test -f "$auto_config"
if ! test -e "$auto_backup"; then cp -p "$auto_config" "$auto_backup"; fi
prepare_stage stop_stock_ui
systemctl stop xochitl.service
xochitl_stopped=1
umask 077
prepare_stage disable_automatic_updates
test "$(grep -c '^\[General\]$' "$auto_config")" = 1
awk '
BEGIN { in_general=0; written=0 }
$0 == "[General]" { print; in_general=1; next }
in_general && /^AutoUpdate=/ { if (!written) print "AutoUpdate=false"; written=1; next }
in_general && /^\[/ { if (!written) print "AutoUpdate=false"; written=1; in_general=0 }
{ print }
END { if (in_general && !written) print "AutoUpdate=false" }
' "$auto_config" > "$auto_partial"
chmod 0600 "$auto_partial"
mv "$auto_partial" "$auto_config"
auto_value="$(awk '
$0 == "[General]" { in_general=1; next }
in_general && /^\[/ { exit }
in_general && /^AutoUpdate=/ { sub(/^AutoUpdate=/, ""); print }
' "$auto_config")"
test "$auto_value" = false
prepare_stage inhibit_xovi
mkdir -p /home/root/.xovi-boot
chmod 0700 /home/root/.xovi-boot
if ! test -e /home/root/.xovi-boot/disable; then
    : > /home/root/.xovi-boot/disable.remarkable-android-owned
    chmod 0600 /home/root/.xovi-boot/disable.remarkable-android-owned
fi
: > /home/root/.xovi-boot/disable
chmod 0600 /home/root/.xovi-boot/disable
if test "$initial_swu_status" = 1; then
    prepare_stage reset_pending_update
    busctl call no.remarkable.update1 /no/remarkable/update1 no.remarkable.update1.Manager ResetStatus >/dev/null
fi
prepare_stage verify_idle_boot_state
if test "$(tr -d '\n' < "$lpgpr_dir/swu_status")" = 1; then
    test -w "$lpgpr_dir/swu_status"
    printf '0\n' > "$lpgpr_dir/swu_status"
fi
test "$(tr -d '\n' < "$lpgpr_dir/swu_status")" = 0
# Repeated preparation must keep an idle, blocked updater closed. On stock
# 3.28 the manager Requires=swupdate.service, so unmasking/restarting only the
# manager fails against the still-masked dependency. Never reopen either unit
# just to verify a state that the boot registers and quiescent services prove.
updater_blocked=0
for unit in update-engine.service swupdate.service; do
    if test "$(readlink "/run/systemd/system/$unit" 2>/dev/null || :)" = /dev/null; then
        updater_blocked=1
    fi
done
if test "$updater_blocked" = 1; then
    prepare_stage reuse_idle_updater
    test "$initial_swu_status" = 0
    for unit in update-engine.service swupdate.service; do
        case "$(systemctl show --property=ActiveState --value "$unit")" in
            inactive|failed) ;; *) exit 44 ;;
        esac
    done
else
    prepare_stage restart_update_manager
    updater_guard_needed=1
    systemctl restart update-engine.service
    prepare_stage reset_update_manager
    busctl call no.remarkable.update1 /no/remarkable/update1 no.remarkable.update1.Manager ResetStatus >/dev/null
    prepare_stage verify_update_manager_idle
    case "$(busctl call no.remarkable.update1 /no/remarkable/update1 no.remarkable.update1.Manager GetStatus)" in
        *UPDATE_STATUS_IDLE*) ;; *) exit 42 ;;
    esac
fi
prepare_stage mask_updater_services
systemctl mask --runtime update-engine.service swupdate.service swupdate.socket rm-apply-ota.service >/dev/null
prepare_stage stop_updater_services
systemctl stop update-engine.service swupdate.service swupdate.socket rm-apply-ota.service
updater_guard_needed=0
prepare_stage restore_stock_ui
systemctl start xochitl.service
xochitl_stopped=0
systemctl -q is-active xochitl.service
prepare_stage verify_runtime_masks
for unit in update-engine.service swupdate.service swupdate.socket rm-apply-ota.service; do
    test "$(readlink "/run/systemd/system/$unit")" = /dev/null
done
prepare_stage sync_stock_settings
sync
trap - EXIT HUP INT TERM
printf 'RMPREPARE_STOCK_READY\n'
"#;

/// One fail-closed selector/reboot transaction. Until the queued marker is
/// printed, EXIT/HUP/INT/TERM restores the running stock selector. A detached
/// 45-second watchdog covers a reboot request that returns but does not occur.
/// The inactive slot starts at failure count 2, so an unacknowledged first boot
/// gets one attempt before firmware falls back to stock. `ack-android-boot`
/// clears the counter only after the complete Android stack proves healthy.
pub const BOOT_TRANSACTION_SCRIPT: &str = r#"set -eu
device="$1"
root_state="$2"
stock_slot="$3"
android_slot="$4"
select_confirmation="$5"
error_path="$6"
tool_hash="$7"
restore_confirmation="$8"
boot_flow_path="$9"
sleep_units="sleep.target suspend.target hibernate.target hybrid-sleep.target suspend-then-hibernate.target"
armed=0
counter_armed=0
original_error_count=
watchdog_pid=
sleep_masked=0
xochitl_stopped=0
restore_stock_userspace() {
    if test "$sleep_masked" = 1; then systemctl unmask --runtime $sleep_units >/dev/null 2>&1 || :; sleep_masked=0; fi
    if test "$xochitl_stopped" = 1; then systemctl start xochitl.service >/dev/null 2>&1 || :; xochitl_stopped=0; fi
}
rollback() {
    trap - EXIT HUP INT TERM
    if test -n "$watchdog_pid"; then kill "$watchdog_pid" 2>/dev/null || :; wait "$watchdog_pid" 2>/dev/null || :; fi
    if test "$armed" = 1; then
        /tmp/rm-slotctl restore-running --device "$device" --root-state "$root_state" \
            --expected-selected "$android_slot" --execute --confirm "$restore_confirmation"
        armed=0
    fi
    if test "$counter_armed" = 1; then
        printf '%s\n' "$original_error_count" > "$error_path" || :
        counter_armed=0
    fi
    restore_stock_userspace
}
# A signal handler that merely returned would let the script carry on to the
# selection after having rolled back, so an interrupted transaction ends here.
trap rollback EXIT
trap 'rollback; exit 48' HUP INT TERM
test "$(sha256sum /tmp/rm-slotctl | cut -d' ' -f1)" = "$tool_hash"
test "$(tr -d '\n' < "$root_state")" = "$stock_slot"
test -w "$error_path"
test -w "$boot_flow_path"
for command in chmod cut sha256sum sleep sync systemctl tr; do
    command -v "$command" >/dev/null 2>&1 || exit 45
done
chmod 0700 /tmp/rm-slotctl
original_error_count="$(tr -d '\n' < "$error_path")"
case "$original_error_count" in 0|1|2|3) ;; *) exit 46 ;; esac
systemctl mask --runtime $sleep_units >/dev/null
sleep_masked=1
printf 'RMINSTALLER_STAGE=boot_stop_stock_ui\n'
systemctl stop xochitl.service
xochitl_stopped=1
if systemctl -q is-active xochitl.service; then exit 44; fi
sync
printf 'regular\n' > "$boot_flow_path"
test "$(tr -d '\n' < "$boot_flow_path")" = regular
printf '2\n' > "$error_path"
test "$(tr -d '\n' < "$error_path")" = 2
counter_armed=1
printf 'RMINSTALLER_STAGE=boot_select_slot\n'
/tmp/rm-slotctl select --device "$device" --root-state "$root_state" \
    --expected-current "$stock_slot" --target "$android_slot" --execute \
    --confirm "$select_confirmation"
armed=1
(
    sleep 45
    if test "$(tr -d '\n' < "$root_state")" = "$stock_slot"; then
        /tmp/rm-slotctl restore-running --device "$device" --root-state "$root_state" \
            --expected-selected "$android_slot" --execute --confirm "$restore_confirmation"
        printf '%s\n' "$original_error_count" > "$error_path" || :
        systemctl unmask --runtime $sleep_units >/dev/null 2>&1 || :
        systemctl start xochitl.service >/dev/null 2>&1 || :
    fi
) </dev/null >/tmp/rm-installer-boot-watchdog.log 2>&1 &
watchdog_pid=$!
# The restart tears this session down. From here on a termination signal means
# the restart is under way, not that it failed, so it must no longer undo the
# selection: rolling back now would restart the tablet into stock while
# reporting nothing. Only a restart request that is itself refused is undone.
# If the restart never happens, the watchdog above restores stock.
trap '' HUP INT TERM PIPE
if ! systemctl --no-block reboot; then
    rollback
    exit 47
fi
armed=0
trap - EXIT
printf 'RMINSTALLER_REBOOT_QUEUED\n' || :
"#;

/// Prove the inactive root is untouched stock of the reviewed baseline before
/// anything writes to it. Mounted read-only with journal loading disabled
/// throughout: this step is allowed to refuse an install, never to change one.
const VERIFY_INACTIVE_ROOT_SCRIPT: &str = r#"set -eu
partition="$1"
base_os="$2"
kernel_release="$3"
quill_sha256="$4"
writers_manifest="$5"
mountpoint="/tmp/rm-installer-installed.$$"
for command in mount umount grep cut tr sha256sum mkdir; do
    command -v "$command" >/dev/null 2>&1 || exit 50
done
grep -q " $mountpoint " /proc/mounts && exit 51
mkdir -p "$mountpoint"
cleanup_verify() {
    trap - EXIT HUP INT TERM
    umount "$mountpoint" 2>/dev/null || :
}
trap cleanup_verify EXIT HUP INT TERM
mount -o ro,noload "$partition" "$mountpoint"
test -f "$mountpoint/etc/os-release"
actual_os="$(grep '^IMG_VERSION=' "$mountpoint/etc/os-release" | cut -d= -f2 | tr -d '\"\n')"
test "$actual_os" = "$base_os" || exit 52
test -d "$mountpoint/usr/lib/modules/$kernel_release" || exit 53
quill="$mountpoint/usr/lib/plugins/scenegraph/libqsgepaper.so"
test -f "$quill" || exit 54
test "$(sha256sum "$quill" | cut -d' ' -f1)" = "$quill_sha256" || exit 55
# An Android host already composed here would pass the checks above, because
# it keeps the stock userspace underneath. These are the marks it leaves.
test ! -e "$mountpoint/usr/lib/remarkable-android" || exit 56
test ! -e "$mountpoint/etc/remarkable-android/device.env" || exit 57
# The boot-writing unit set is the reviewed surface. Any addition, removal or
# change means this baseline was not the one the payload was audited against.
( cd "$mountpoint" && sha256sum -c "$writers_manifest" >/dev/null 2>&1 ) || exit 58
umount "$mountpoint"
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_BASE_VERIFIED\n'
"#;

/// Repair only the offline inactive root's ext4 metadata. The stock root is
/// normally consumed through a read-only verified mapping, so its raw journal
/// may be unusable even when the files are sound. `e2fsck` status 1 means it
/// corrected errors successfully; every other non-zero status is a stop.
const NORMALIZE_INACTIVE_FILESYSTEM_SCRIPT: &str = r#"set -eu
partition="$1"
case "$partition" in
    /dev/mmcblk[0-9]p2|/dev/mmcblk[0-9]p3) ;;
    *) exit 59 ;;
esac
for command in e2fsck grep sync; do
    command -v "$command" >/dev/null 2>&1 || exit 59
done
if grep -q "^$partition " /proc/mounts; then exit 59; fi
status=0
e2fsck -fy "$partition" || status=$?
case "$status" in
    0|1) ;;
    *) exit "$status" ;;
esac
sync
printf 'RMINSTALLER_FILESYSTEM_NORMALIZED\n'
"#;

/// Identify the kernel of a mounted, read-only stock root without assuming how
/// that stock release names its boot image. Stock 3.28 points `boot/<fit>` at a
/// file named after the kernel release; 3.29 ships a plain file on the Paper
/// Pro and a model-named link target on the Move. What every release has in
/// common is one regular boot image inside the root and exactly one kernel
/// module tree, whose name is the kernel release.
///
/// Reads `mountpoint`, `stock_fit_name` and `declared_stock_kernel` (may be
/// empty for an installation that predates that field); sets `stock_kernel`.
/// Any ambiguity exits 81 before the caller touches the boot selector.
pub const STOCK_KERNEL_IDENTITY_SCRIPT: &str = r#"stock_fit="$mountpoint/boot/$stock_fit_name"
if test -L "$stock_fit"; then
    stock_fit_link="$(readlink "$stock_fit")"
    case "$stock_fit_link" in
        ''|*/*) exit 81 ;;
        "$stock_fit_name"-?*) ;;
        *) exit 81 ;;
    esac
    test ! -L "$mountpoint/boot/$stock_fit_link" || exit 81
    test -f "$mountpoint/boot/$stock_fit_link" || exit 81
else
    test -f "$stock_fit" || exit 81
fi
test -s "$stock_fit" || exit 81
stock_kernel=
for stock_modules in "$mountpoint"/usr/lib/modules/*; do
    test -d "$stock_modules" || continue
    test ! -L "$stock_modules" || exit 81
    test -z "$stock_kernel" || exit 81
    stock_kernel="${stock_modules##*/}"
done
case "$stock_kernel" in ''|*[!A-Za-z0-9._+-]*) exit 81 ;; esac
if test -n "$declared_stock_kernel"; then
    test "$stock_kernel" = "$declared_stock_kernel" || exit 81
fi
"#;

/// A separate, strictly non-writing check after normalization. Composition
/// cannot begin unless the repaired inactive root is now clean.
const VERIFY_INACTIVE_FILESYSTEM_SCRIPT: &str = r#"set -eu
partition="$1"
case "$partition" in
    /dev/mmcblk[0-9]p2|/dev/mmcblk[0-9]p3) ;;
    *) exit 59 ;;
esac
for command in e2fsck grep; do
    command -v "$command" >/dev/null 2>&1 || exit 59
done
if grep -q "^$partition " /proc/mounts; then exit 59; fi
e2fsck -fn "$partition"
printf 'RMINSTALLER_FILESYSTEM_VERIFIED\n'
"#;

/// The host SSH daemon is available well before Android. Require each unit
/// independently: `systemctl is-active a b c` succeeds when only one named
/// unit is active on this systemd version, which previously let an inactive
/// container pass. The boot-success unit and marker prove framework
/// `sys.boot_completed` was observed and the Android failure counter cleared.
const CONFIRM_ANDROID_HEALTHY_SCRIPT: &str = r#"set -u
expected_slot="$1"
root_state="$2"
case "$expected_slot" in a|b) ;; *) exit 100 ;; esac
seen_slot="$(tr -d '\n' < "$root_state" 2>/dev/null || true)"
smoke=missing
test -x /usr/lib/remarkable-android/device-smoke-test && smoke=present
units=
units_ready=1
for unit in rm-android-container.service rm-android-displayd.service \
    rm-androidd.service rm-inkd.service rm-android-boot-success.service \
    rm-android-sessiond.service; do
    state="$(systemctl is-active "$unit" 2>/dev/null || true)"
    test -n "$state" || state=unknown
    units="${units}${units:+,}${unit%.service}=$state"
    test "$state" = active || units_ready=0
done
ready=missing
test -f /run/remarkable-android/android-ready && ready=present
session="$(tr -d '\n' < /run/rm-session/state 2>/dev/null || true)"
test -n "$session" || session=missing
gpu=missing
if test -r /run/remarkable-android/gpu-status; then
    gpu_selected="$(sed -n 's/^selected=//p' /run/remarkable-android/gpu-status)"
    gpu_reason="$(sed -n 's/^reason=//p' /run/remarkable-android/gpu-status)"
    gpu="${gpu_selected:-unknown}:${gpu_reason:-unknown}"
fi
if test "$seen_slot" = "$expected_slot" && test "$smoke" = present && \
   test "$units_ready" = 1 && test "$ready" = present && \
   test "$session" = android; then
    printf 'RMINSTALLER_ANDROID_HEALTHY\n'
    exit 0
fi
printf 'RMINSTALLER_ANDROID_PENDING slot=%s smoke=%s units=%s ready=%s session=%s gpu=%s\n' \
    "${seen_slot:-unknown}" "$smoke" "$units" "$ready" "$session" "$gpu"
exit 3
"#;

/// Compose the Android host onto the verified running-stock copy just seeded
/// into the inactive slot: mask the stock boot writers, unpack the payload,
/// write `device.env`, and move unit enablement from Xochitl to the host
/// services. Every failure unmounts and leaves the running stock slot intact.
const COMPOSE_ROOT_SCRIPT: &str = r#"set -eu
partition="$1"
payload="$2"
payload_sha256="$3"
writers_manifest="$4"
device_env="$5"
units="$6"
boot_state_dir="$7"
# Stock units only this release's stock base ships, stated by the signed
# release and masked in addition to the fixed set below. Absent for older
# releases, whose bases need nothing more.
extra_masks="${8:-}"
mountpoint=/tmp/rm-installer-target
for command in mount umount tar grep find sha256sum ln rm mkdir cp chmod sed sync; do
    command -v "$command" >/dev/null 2>&1 || exit 60
done
case "$boot_state_dir" in
    /sys/*) ;;
    *) exit 60 ;;
esac
case "$boot_state_dir" in
    *[!A-Za-z0-9_./:@-]*) exit 60 ;;
esac
test "$(sha256sum "$payload" | cut -d' ' -f1)" = "$payload_sha256" || exit 61
# Unpacking happens over a mounted root, so a member that escapes it must stop
# the install. Mirrors the same refusal in build-android-host-image.sh.
tar -tf "$payload" | grep -E '(^/|(^|/)\.\.(/|$))' >/dev/null && exit 68
grep -q " $mountpoint " /proc/mounts && exit 62
mkdir -p "$mountpoint"
cleanup_compose() {
    status=$?
    trap - EXIT HUP INT TERM
    sync 2>/dev/null || :
    umount "$mountpoint" 2>/dev/null || :
    exit "$status"
}
trap cleanup_compose EXIT HUP INT TERM
mount "$partition" "$mountpoint"
test -d "$mountpoint/usr/lib/modules"
test -d "$mountpoint/usr/lib/systemd/system"
# Mask the stock boot writers first. If anything later fails, the slot is a
# stock root that cannot reselect itself, which is inert rather than harmful.
while read -r digest relative; do
    test -n "$relative" || continue
    if test -e "$mountpoint/$relative"; then ln -sfn /dev/null "$mountpoint/$relative"; fi
done < "$writers_manifest"
tar -xf "$payload" -C "$mountpoint" --numeric-owner
oci_config="$mountpoint/usr/lib/remarkable-android/oci/config.json"
test -f "$oci_config" || exit 69
test "$(grep -Fc '"@RM_BOOT_STATE_SYSFS_DIR@"' "$oci_config")" = 1 || exit 69
sed -i "s|\"@RM_BOOT_STATE_SYSFS_DIR@\"|\"$boot_state_dir\"|" "$oci_config"
test "$(grep -Fc '"@RM_BOOT_STATE_SYSFS_DIR@"' "$oci_config")" = 0 || exit 69
test "$(grep -Fc "\"$boot_state_dir\"" "$oci_config")" = 1 || exit 69
mkdir -p "$mountpoint/etc/remarkable-android"
cp "$device_env" "$mountpoint/etc/remarkable-android/device.env"
chmod 0600 "$mountpoint/etc/remarkable-android/device.env"
cp "$writers_manifest" "$mountpoint/usr/lib/remarkable-android/stock-boot-writers.sha256"
chmod 0444 "$mountpoint/usr/lib/remarkable-android/stock-boot-writers.sha256"
mkdir -p "$mountpoint/etc/systemd/system/multi-user.target.wants" \
    "$mountpoint/etc/systemd/system/sysinit.target.wants"
# Mask the stock activation units as well as their audited writer binaries.
# Leaving rm-sanity.timer enabled while rm-sanity.sh points at /dev/null makes
# the timer fail about 60 seconds into Android startup and enter
# emergency.target. Keep this list byte-for-byte aligned with the proven image
# builder; the masks live only on the disposable Android slot.
android_slot_masks='boot-reason-check.service boot-reason-check-shutdown.service rm-apply-ota.service rm-emergency.service rm-reset-boot-count.service rm-sanity.service rm-sanity.timer swupdate.service swupdate.socket swupdate-progress.service update-engine.service xovi-boot.service xovi-tripletap.service'
for masked in $android_slot_masks $extra_masks; do
    ln -sfn /dev/null "$mountpoint/etc/systemd/system/$masked"
done
for service in $units; do
    test -f "$mountpoint/usr/lib/systemd/system/$service" || exit 63
    ln -sfn "../../../../usr/lib/systemd/system/$service" \
        "$mountpoint/etc/systemd/system/multi-user.target.wants/$service"
done
# Retire the former per-boot stock preselection and early on-device chooser.
# The confirmed installer transaction selects Android persistently; the
# vendor's failure counter remains the automatic path back to untouched stock.
rm -f "$mountpoint/usr/sbin/rm-android-bootmenu" \
    "$mountpoint/usr/lib/remarkable-android/select-stock-next" \
    "$mountpoint/usr/lib/systemd/system/rm-android-bootmenu.service" \
    "$mountpoint/usr/lib/systemd/system/rm-stock-next.service" \
    "$mountpoint/etc/systemd/system/sysinit.target.wants/rm-stock-next.service"
# Xochitl must not start on the Android slot; the session broker owns it.
rm -f "$mountpoint/etc/systemd/system/multi-user.target.wants/xochitl.service" \
    "$mountpoint/usr/lib/systemd/system/multi-user.target.wants/xochitl.service" \
    "$mountpoint/etc/systemd/system/xochitl.service"
# Stock sync BindsTo=Xochitl: its boot link would cancel queued Android
# display startup during the PIN handoff. Remove only boot enablement;
# normal broker-owned Xochitl sessions still Wants=rm-sync.service.
rm -f "$mountpoint/etc/systemd/system/multi-user.target.wants/rm-sync.service" \
    "$mountpoint/usr/lib/systemd/system/multi-user.target.wants/rm-sync.service"
test -z "$(find "$mountpoint/etc/systemd" "$mountpoint/usr/lib/systemd" -type l -name rm-sync.service 2>/dev/null)" || exit 67
test -f "$mountpoint/etc/systemd/system/xochitl.service.d/zz-rm-session.conf" || exit 65
test -f "$mountpoint/usr/lib/systemd/system/xochitl.service" || exit 66
test -z "$(find "$mountpoint/etc/systemd" "$mountpoint/usr/lib/systemd" -type l -name xochitl.service 2>/dev/null)" || exit 67
sync
umount "$mountpoint"
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_ROOT_COMPOSED\n'
"#;

/// Read the composed slot back and check every file the payload placed, plus
/// unit enablement and `device.env`. Per-file digests are what replaces the
/// whole-image read-back that writing a sealed image used to give.
const VERIFY_COMPOSED_ROOT_SCRIPT: &str = r#"set -eu
partition="$1"
file_manifest="$2"
units="$3"
required_paths="$4"
boot_state_dir="$5"
extra_masks="${6:-}"
mountpoint=/tmp/rm-installer-target
oci_relative=usr/lib/remarkable-android/oci/config.json
oci_verify="/tmp/rm-installer-oci-config.$$"
for command in mount umount grep find sha256sum mkdir readlink sed cp rm stat; do
    command -v "$command" >/dev/null 2>&1 || exit 69
done
case "$boot_state_dir" in
    /sys/*) ;;
    *) exit 69 ;;
esac
case "$boot_state_dir" in
    *[!A-Za-z0-9_./:@-]*) exit 69 ;;
esac
grep -q " $mountpoint " /proc/mounts && exit 70
mkdir -p "$mountpoint"
cleanup_check() {
    trap - EXIT HUP INT TERM
    rm -f "$oci_verify"
    umount "$mountpoint" 2>/dev/null || :
}
trap cleanup_check EXIT HUP INT TERM
mount -o ro,noload "$partition" "$mountpoint"
oci_config="$mountpoint/$oci_relative"
verify_payload_permissions "$mountpoint" /tmp/rm-installer-payload.permissions || exit 80
test -f "$oci_config" || exit 71
test "$(grep -Fc '"@RM_BOOT_STATE_SYSFS_DIR@"' "$oci_config")" = 0 || exit 71
test "$(grep -Fc "\"$boot_state_dir\"" "$oci_config")" = 1 || exit 71
test "$(grep -c "  $oci_relative$" "$file_manifest")" = 1 || exit 71
expected_oci_digest="$(sed -n "s|^\([0-9a-f]\{64\}\)  $oci_relative$|\1|p" "$file_manifest")"
case "$expected_oci_digest" in
    ''|*[!0-9a-f]*) exit 71 ;;
esac
test "${#expected_oci_digest}" = 64 || exit 71
cp "$oci_config" "$oci_verify"
sed -i "s|\"$boot_state_dir\"|\"@RM_BOOT_STATE_SYSFS_DIR@\"|" "$oci_verify"
printf '%s  %s\n' "$expected_oci_digest" "$oci_verify" | sha256sum -c - >/dev/null || exit 71
grep -v "  $oci_relative$" "$file_manifest" | \
    ( cd "$mountpoint" && sha256sum -c - >/dev/null ) || exit 71
test -f "$mountpoint/etc/remarkable-android/device.env" || exit 72
test ! -e "$mountpoint/etc/systemd/system/sysinit.target.wants/rm-stock-next.service" || exit 74
test ! -e "$mountpoint/usr/sbin/rm-android-bootmenu" || exit 74
test ! -e "$mountpoint/usr/lib/remarkable-android/select-stock-next" || exit 74
test ! -e "$mountpoint/usr/lib/systemd/system/rm-android-bootmenu.service" || exit 74
test ! -e "$mountpoint/usr/lib/systemd/system/rm-stock-next.service" || exit 74
test ! -e "$mountpoint/etc/systemd/system/multi-user.target.wants/xochitl.service" || exit 75
# PIN-capable payloads must retain the same no-autostart contract on read-back.
if test -f "$mountpoint/usr/lib/systemd/system/rm-android-home-unlock.service"; then
    test -z "$(find "$mountpoint/etc/systemd" "$mountpoint/usr/lib/systemd" -type l -name rm-sync.service 2>/dev/null)" || exit 75
fi
android_slot_masks='boot-reason-check.service boot-reason-check-shutdown.service rm-apply-ota.service rm-emergency.service rm-reset-boot-count.service rm-sanity.service rm-sanity.timer swupdate.service swupdate.socket swupdate-progress.service update-engine.service xovi-boot.service xovi-tripletap.service'
for masked in $android_slot_masks $extra_masks; do
    path="$mountpoint/etc/systemd/system/$masked"
    test -L "$path" || exit 79
    test "$(readlink "$path")" = /dev/null || exit 79
done
for service in $units; do
    test -L "$mountpoint/etc/systemd/system/multi-user.target.wants/$service" || exit 76
done
for required in $required_paths; do
    test -e "$mountpoint/$required" || exit 77
done
test -z "$(find "$mountpoint/etc/systemd" "$mountpoint/usr/lib/systemd" -type l -name xochitl.service 2>/dev/null)" || exit 78
rm -f "$oci_verify"
umount "$mountpoint"
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_ROOT_VERIFIED\n'
"#;

/// Read-only proof for the standalone boot action. A recognisable directory
/// is not enough: every file from the signed host payload, the exact generated
/// device mapping, both immutable runtime layers, unit enablement and Android
/// storage shape must agree before the selector transaction is available.
const VERIFY_INSTALLED_ANDROID_SCRIPT: &str = r#"set -eu
partition="$1"
base_os="$2"
kernel_release="$3"
quill_sha256="$4"
file_manifest="$5"
units="$6"
required_paths="$7"
boot_state_dir="$8"
expected_env="$9"
runtime_channel="${10}"
rootfs_sha256="${11}"
overlay_sha256="${12}"
data_bytes="${13}"
slotctl_sha256="${14}"
extra_masks="${15:-}"
mountpoint=/tmp/rm-installer-target
oci_relative=usr/lib/remarkable-android/oci/config.json
oci_verify="/tmp/rm-installer-oci-config.$$"
env_verify="/tmp/rm-installer-device-env.$$"
for command in chmod cp cut find grep mkdir mount readlink rm rmdir sed sha256sum stat tr umount; do
    command -v "$command" >/dev/null 2>&1 || exit 110
done
case "$partition" in /dev/mmcblk[0-9]p2|/dev/mmcblk[0-9]p3) ;; *) exit 110 ;; esac
case "$boot_state_dir" in /sys/*) ;; *) exit 110 ;; esac
case "$boot_state_dir" in *[!A-Za-z0-9_./:@-]*) exit 110 ;; esac
case "$runtime_channel" in ''|*[!A-Za-z0-9_-]*) exit 110 ;; esac
case "$data_bytes" in ''|*[!0-9]*) exit 110 ;; esac
for digest in "$quill_sha256" "$rootfs_sha256" "$overlay_sha256" "$slotctl_sha256"; do
    test "${#digest}" = 64 || exit 110
    case "$digest" in *[!0-9a-f]*) exit 110 ;; esac
done
umask 077
mkdir "$mountpoint"
cleanup_installed() {
    status=$?
    trap - EXIT HUP INT TERM
    rm -f "$oci_verify" "$env_verify"
    umount "$mountpoint" 2>/dev/null || :
    rmdir "$mountpoint" 2>/dev/null || :
    exit "$status"
}
trap cleanup_installed EXIT HUP INT TERM
printf 'RMINSTALLER_STAGE=verify_mount\n'
mount -o ro,noload "$partition" "$mountpoint"
printf 'RMINSTALLER_STAGE=verify_host\n'
actual_os="$(sed -n 's/^IMG_VERSION=//p' "$mountpoint/etc/os-release" | tr -d '\"\n')"
verify_payload_permissions "$mountpoint" /tmp/rm-installer-payload.permissions || exit 125
test "$actual_os" = "$base_os" || exit 112
test -d "$mountpoint/usr/lib/modules/$kernel_release" || exit 113
quill="$mountpoint/usr/lib/plugins/scenegraph/libqsgepaper.so"
test -f "$quill" || exit 114
test "$(sha256sum "$quill" | cut -d' ' -f1)" = "$quill_sha256" || exit 115

# The OCI config is device-rendered at install time. Restore its one
# placeholder in a temporary copy before comparing it with the archive digest.
oci_config="$mountpoint/$oci_relative"
test -f "$oci_config" || exit 116
test "$(grep -Fc '"@RM_BOOT_STATE_SYSFS_DIR@"' "$oci_config")" = 0 || exit 116
test "$(grep -Fc "\"$boot_state_dir\"" "$oci_config")" = 1 || exit 116
test "$(grep -c "  $oci_relative$" "$file_manifest")" = 1 || exit 116
expected_oci_digest="$(sed -n "s|^\([0-9a-f]\{64\}\)  $oci_relative$|\1|p" "$file_manifest")"
test "${#expected_oci_digest}" = 64 || exit 116
cp "$oci_config" "$oci_verify"
sed -i "s|\"$boot_state_dir\"|\"@RM_BOOT_STATE_SYSFS_DIR@\"|" "$oci_verify"
printf '%s  %s\n' "$expected_oci_digest" "$oci_verify" | sha256sum -c - >/dev/null || exit 116
grep -v "  $oci_relative$" "$file_manifest" | \
    ( cd "$mountpoint" && sha256sum -c - >/dev/null ) || exit 117

printf 'RMINSTALLER_STAGE=verify_mapping\n'
actual_env="$mountpoint/etc/remarkable-android/device.env"
test -f "$actual_env" && test -f "$expected_env" || exit 118
if grep -q '^RM_STOCK_KERNEL_RELEASE=' "$actual_env"; then
    test "$(sha256sum "$actual_env" | cut -d' ' -f1)" = \
         "$(sha256sum "$expected_env" | cut -d' ' -f1)" || exit 118
else
    # Installations created before the recovery bridge did not retain this
    # one metadata field. Permit precisely that legacy omission; every older
    # field and every installed payload byte must still match exactly.
    test "$(grep -c '^RM_STOCK_KERNEL_RELEASE=' "$expected_env")" = 1 || exit 118
    grep -v '^RM_STOCK_KERNEL_RELEASE=' "$expected_env" > "$env_verify"
    test "$(sha256sum "$actual_env" | cut -d' ' -f1)" = \
         "$(sha256sum "$env_verify" | cut -d' ' -f1)" || exit 118
fi
test ! -e "$mountpoint/usr/sbin/rm-android-bootmenu" || exit 120
test ! -e "$mountpoint/usr/lib/remarkable-android/select-stock-next" || exit 120
test ! -e "$mountpoint/usr/lib/systemd/system/rm-android-bootmenu.service" || exit 120
test ! -e "$mountpoint/usr/lib/systemd/system/rm-stock-next.service" || exit 120
test ! -e "$mountpoint/etc/systemd/system/sysinit.target.wants/rm-stock-next.service" || exit 120
test ! -e "$mountpoint/etc/systemd/system/multi-user.target.wants/xochitl.service" || exit 121
# Preserve older installed-payload compatibility, but never claim a new
# PIN-capable root is safe when its conflicting sync boot link remains.
if test -f "$mountpoint/usr/lib/systemd/system/rm-android-home-unlock.service"; then
    test -z "$(find "$mountpoint/etc/systemd" "$mountpoint/usr/lib/systemd" -type l -name rm-sync.service 2>/dev/null)" || exit 121
fi
android_slot_masks='boot-reason-check.service boot-reason-check-shutdown.service rm-apply-ota.service rm-emergency.service rm-reset-boot-count.service rm-sanity.service rm-sanity.timer swupdate.service swupdate.socket swupdate-progress.service update-engine.service xovi-boot.service xovi-tripletap.service'
for masked in $android_slot_masks $extra_masks; do
    path="$mountpoint/etc/systemd/system/$masked"
    test -L "$path" && test "$(readlink "$path")" = /dev/null || exit 122
done
for service in $units; do
    test -L "$mountpoint/etc/systemd/system/multi-user.target.wants/$service" || exit 123
done
for required in $required_paths; do
    test -e "$mountpoint/$required" || exit 124
done

runtime_root="/home/root/.local/share/remarkable-android/$runtime_channel"
rootfs="$runtime_root/redroid-rootfs.squashfs"
overlay="$runtime_root/remarkable-android-overlay.squashfs"
data="$runtime_root/android-data.ext4"
printf 'RMINSTALLER_STAGE=verify_rootfs\n'
test "$(sha256sum "$rootfs" | cut -d' ' -f1)" = "$rootfs_sha256" || exit 125
printf 'RMINSTALLER_STAGE=verify_overlay\n'
test "$(sha256sum "$overlay" | cut -d' ' -f1)" = "$overlay_sha256" || exit 126
printf 'RMINSTALLER_STAGE=verify_data\n'
test "$(stat -c '%s:%u:%g:%a' "$data")" = "$data_bytes:0:0:600" || exit 127

# Reuse only the authenticated slot tool, staging it in RAM after all checks.
# Never execute or modify files in the read-only Android root.
printf 'RMINSTALLER_STAGE=verify_slot_tool\n'
slotctl="$mountpoint/usr/sbin/rm-slotctl"
test -f "$slotctl" && test ! -L "$slotctl" || exit 128
test "$(sha256sum "$slotctl" | cut -d' ' -f1)" = "$slotctl_sha256" || exit 128
rm -f /tmp/rm-slotctl
cp "$slotctl" /tmp/rm-slotctl
test "$(sha256sum /tmp/rm-slotctl | cut -d' ' -f1)" = "$slotctl_sha256" || exit 128
chmod 700 /tmp/rm-slotctl

printf 'RMINSTALLER_STAGE=verify_unmount\n'
rm -f "$oci_verify" "$env_verify"
umount "$mountpoint"
rmdir "$mountpoint"
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_ANDROID_INSTALL_VERIFIED\n'
"#;

/// Settle the Android userdata image on the tablet: keep, repair, replace or
/// create it. One script serves the early check and the later creation so
/// both apply the same rules to a file an earlier installation left behind.
///
/// A session that ended without a clean shutdown (power loss, or a fallback to
/// stock while Android slept) leaves the image with an unreplayed journal. The
/// Android host repairs exactly that before every mount, so the installer does
/// the same instead of treating it as damage. A read-only check comes first
/// and a sound image is never written. Only when that check reports a problem
/// does `e2fsck -fp` apply the fixes that need no decision, after which the
/// read-only check must pass. From the repair, status 0 or 1 means everything
/// was corrected and 4 to 7 that errors remain; 8 or more means the check
/// itself could not run, which says nothing about the data and must never
/// lead to replacing it.
///
/// Creation is byte-for-byte the sparse-file operation of
/// `scripts/create-data-image.sh`, which is the whole reason an empty
/// eight-gigabyte file never needed uploading. Stock 3.28 does not ship
/// `truncate`, so use its audited 64-bit `dd` instead.
///
/// Exit status: 80 required tool missing, 81 existing file is not a reusable
/// image, 82 existing image has errors that could not be repaired
/// automatically, 83 and 84 a newly created image is wrong, 85 an Android
/// image is in use, 86 the check could not run, 87 refused arguments.
pub const ANDROID_STORAGE_FUNCTIONS: &str = r#"set -eu
storage_base=/home/root/.local/share/remarkable-android
storage_in_use() {
    for backing in /sys/block/loop*/loop/backing_file; do
        test -r "$backing" || continue
        IFS= read -r backing_path < "$backing" || return 0
        case "$backing_path" in "$runtime_root"/*) return 0 ;; esac
    done
    if grep -q " $runtime_root/" /proc/mounts 2>/dev/null; then return 0; fi
    return 1
}
storage_shape() {
    stat -c '%s:%u:%g:%a' "$1"
}
# Sets storage_outcome to KEPT or REPAIRED, or exits with the reason.
settle_existing_storage() {
    test -f "$destination" && test ! -L "$destination" || exit 81
    test "$(storage_shape "$destination")" = "$size_bytes:0:0:600" || exit 81
    if storage_in_use; then exit 85; fi
    check_status=0
    e2fsck -fn "$destination" >/dev/null 2>&1 || check_status=$?
    if test "$check_status" = 0; then
        printf 'RMINSTALLER_STORAGE_FSCK check=0 repair=none verify=none\n'
        storage_outcome=KEPT
        return 0
    fi
    repair_status=0
    e2fsck -fp "$destination" >/dev/null 2>&1 || repair_status=$?
    case "$repair_status" in
        0|1) ;;
        4|5|6|7)
            printf 'RMINSTALLER_STORAGE_FSCK check=%s repair=%s verify=none\n' "$check_status" "$repair_status"
            exit 82
            ;;
        *)
            printf 'RMINSTALLER_STORAGE_FSCK check=%s repair=%s verify=none\n' "$check_status" "$repair_status"
            exit 86
            ;;
    esac
    verify_status=0
    e2fsck -fn "$destination" >/dev/null 2>&1 || verify_status=$?
    printf 'RMINSTALLER_STORAGE_FSCK check=%s repair=%s verify=%s\n' "$check_status" "$repair_status" "$verify_status"
    if test "$verify_status" != 0; then
        if test "$(( verify_status & 4 ))" != 0; then exit 82; fi
        exit 86
    fi
    sync
    storage_outcome=REPAIRED
}
android_storage_main() {
    mode="$1"
    destination="$2"
    size_bytes="$3"
    label="${4:-}"
    case "$mode" in check|replace|create) ;; *) exit 87 ;; esac
    case "$size_bytes" in ''|*[!0-9]*) exit 87 ;; esac
    # Only this project's userdata image is ever repaired, removed or created.
    case "$destination" in
        "$storage_base"/*/android-data.ext4) ;;
        *) exit 87 ;;
    esac
    runtime_root="${destination%/android-data.ext4}"
    runtime_channel="${runtime_root#"$storage_base"/}"
    case "$runtime_channel" in ''|*[!A-Za-z0-9_-]*) exit 87 ;; esac
    for command in dd mkfs.ext4 e2fsck stat chmod chown dirname mkdir mv rm sync grep; do
        command -v "$command" >/dev/null 2>&1 || exit 80
    done
    # Do not follow a channel or parent symlink outside the reviewed directory.
    for parent in /home/root /home/root/.local /home/root/.local/share "$storage_base" "$runtime_root"; do
        test ! -L "$parent" || exit 87
    done
    partial="$destination.partial"
    case "$mode" in
        check)
            if test -e "$destination" || test -L "$destination"; then
                settle_existing_storage
                printf 'RMINSTALLER_STORAGE_%s\n' "$storage_outcome"
            else
                printf 'RMINSTALLER_STORAGE_ABSENT\n'
            fi
            ;;
        replace)
            # The user made the separate irreversible choice to start with
            # fresh storage. An attached image belongs to a running session.
            if storage_in_use; then exit 85; fi
            test ! -d "$destination" || exit 81
            if test -e "$destination" || test -L "$destination" || test -e "$partial" || test -L "$partial"; then
                rm -f "$destination" "$partial"
                for removed in "$destination" "$partial"; do
                    test ! -e "$removed" && test ! -L "$removed" || exit 81
                done
                sync
                printf 'RMINSTALLER_STORAGE_REMOVED\n'
            else
                printf 'RMINSTALLER_STORAGE_ABSENT\n'
            fi
            ;;
        create)
            test -n "$label" || exit 87
            if test -e "$destination" || test -L "$destination"; then
                settle_existing_storage
                printf 'RMINSTALLER_STORAGE_%s\n' "$storage_outcome"
                return 0
            fi
            mkdir -p "$(dirname "$destination")"
            rm -f "$partial"
            cleanup_storage() {
                status=$?
                trap - EXIT HUP INT TERM
                rm -f "$partial"
                exit "$status"
            }
            trap cleanup_storage EXIT HUP INT TERM
            dd if=/dev/zero of="$partial" bs=1 count=0 seek="$size_bytes" 2>/dev/null
            mkfs.ext4 -F -L "$label" -m 0 -E lazy_itable_init=0,lazy_journal_init=0 "$partial" >/dev/null 2>&1
            test "$(stat -c '%s' "$partial")" = "$size_bytes" || exit 83
            chown 0:0 "$partial"
            chmod 0600 "$partial"
            e2fsck -fn "$partial" >/dev/null 2>&1 || exit 84
            mv "$partial" "$destination"
            sync
            trap - EXIT HUP INT TERM
            printf 'RMINSTALLER_STORAGE_CREATED\n'
            ;;
    esac
}
"#;

/// The storage functions followed by their single entry point.
fn android_storage_command(mode: &str, destination: &str, size_bytes: u64, label: &str) -> String {
    format!(
        "sh -c {} rm-installer {} {} {} {}",
        shell_quote(&format!(
            "{ANDROID_STORAGE_FUNCTIONS}\nandroid_storage_main \"$@\"\n"
        )),
        shell_quote(mode),
        shell_quote(destination),
        shell_quote(&size_bytes.to_string()),
        shell_quote(label),
    )
}

/// Remove only the Android runtime owned by this project. This runs only after
/// the inactive stock root has been restored and read back. The exact prefix
/// check prevents a malformed plan from turning `rm` into a general-purpose
/// deletion primitive; user documents live elsewhere and are never named.
const REMOVE_ANDROID_RUNTIME_SCRIPT: &str = r#"set -eu
runtime_root="$1"
delete_user_data="$2"
case "$runtime_root" in
    /home/root/.local/share/remarkable-android/*)
        runtime_channel="${runtime_root#/home/root/.local/share/remarkable-android/}"
        case "$runtime_channel" in ''|*[!A-Za-z0-9_-]*) exit 90 ;; esac
        ;;
    *) exit 90 ;;
esac
case "$delete_user_data" in yes|no) ;; *) exit 91 ;; esac
for command in rm rmdir sync readlink; do
    command -v "$command" >/dev/null 2>&1 || exit 92
done
# Do not follow a channel or parent symlink outside the reviewed directory.
for parent in /home/root /home/root/.local /home/root/.local/share /home/root/.local/share/remarkable-android "$runtime_root"; do
    test ! -L "$parent" || exit 94
done
if test -e "$runtime_root"; then
    test -d "$runtime_root" || exit 94
    test "$(readlink -f "$runtime_root")" = "$runtime_root" || exit 94
fi
# An unlinked, still-mounted userdata image would keep running until reboot.
# Refuse cleanup while any runtime image remains attached to a loop device.
for backing in /sys/block/loop*/loop/backing_file; do
    test -r "$backing" || continue
    IFS= read -r backing_path < "$backing" || exit 95
    case "$backing_path" in "$runtime_root"/*) exit 95 ;; esac
done
rm -f "$runtime_root/redroid-rootfs.squashfs" \
    "$runtime_root/remarkable-android-overlay.squashfs"
for rollback in "$runtime_root"/rollback-*; do
    test -e "$rollback" || test -L "$rollback" || continue
    rm -f "$rollback"
done
if test "$delete_user_data" = yes; then
    rm -f "$runtime_root/android-data.ext4" "$runtime_root/android-data.ext4.partial"
fi
for removed in "$runtime_root/redroid-rootfs.squashfs" "$runtime_root/remarkable-android-overlay.squashfs" "$runtime_root"/rollback-*; do
    test ! -e "$removed" && test ! -L "$removed" || exit 96
done
if test "$delete_user_data" = yes; then
    for removed in "$runtime_root/android-data.ext4" "$runtime_root/android-data.ext4.partial"; do
        test ! -e "$removed" && test ! -L "$removed" || exit 96
    done
    printf 'RMINSTALLER_USERDATA_REMOVED\n'
fi
rmdir "$runtime_root" 2>/dev/null || :
sync
printf 'RMINSTALLER_RUNTIME_REMOVED\n'
"#;

/// Undo the persistent stock-policy guards installed by PREPARE_STOCK_SCRIPT
/// without overwriting unrelated settings that may have changed since the
/// install. A pre-existing Xovi kill switch is deliberately retained: only
/// the marker created alongside a new switch proves ownership.
const RESTORE_STOCK_POLICY_SCRIPT: &str = r#"set -eu
auto_config=/home/root/.config/remarkable/xochitl.conf
auto_backup="${auto_config}.pre-remarkable-android"
auto_partial="${auto_config}.remarkable-android-uninstall.partial"
xovi_disable=/home/root/.xovi-boot/disable
xovi_owned=/home/root/.xovi-boot/disable.remarkable-android-owned
for command in awk chmod grep mv readlink rm sync systemctl; do
    command -v "$command" >/dev/null 2>&1 || exit 93
done
cleanup_policy() {
    status=$?
    trap - EXIT HUP INT TERM
    rm -f "$auto_partial"
    exit "$status"
}
trap cleanup_policy EXIT HUP INT TERM
if test -e "$auto_backup"; then
    test -f "$auto_backup"
    test -f "$auto_config"
    test "$(grep -c '^\[General\]$' "$auto_config")" = 1
    backup_count="$(awk '
$0 == "[General]" { in_general=1; next }
in_general && /^\[/ { in_general=0 }
in_general && /^AutoUpdate=/ { count++ }
END { print count + 0 }
' "$auto_backup")"
    case "$backup_count" in 0) have_value=0; desired=false ;; 1)
        have_value=1
        desired="$(awk '
$0 == "[General]" { in_general=1; next }
in_general && /^\[/ { exit }
in_general && /^AutoUpdate=/ { sub(/^AutoUpdate=/, ""); print; exit }
' "$auto_backup")"
        case "$desired" in true|false) ;; *) exit 94 ;; esac
        ;; *) exit 94 ;;
    esac
    awk -v have_value="$have_value" -v desired="$desired" '
BEGIN { in_general=0; written=0 }
$0 == "[General]" { print; in_general=1; next }
in_general && /^AutoUpdate=/ {
    if (have_value && !written) print "AutoUpdate=" desired
    written=1
    next
}
in_general && /^\[/ {
    if (have_value && !written) print "AutoUpdate=" desired
    in_general=0
}
{ print }
END { if (in_general && have_value && !written) print "AutoUpdate=" desired }
' "$auto_config" > "$auto_partial"
    chmod 0600 "$auto_partial"
    mv "$auto_partial" "$auto_config"
    rm -f "$auto_backup"
fi
if test -e "$xovi_owned"; then
    test -f "$xovi_owned"
    rm -f "$xovi_disable" "$xovi_owned"
fi
units='update-engine.service swupdate.service swupdate.socket rm-apply-ota.service'
systemctl unmask --runtime $units >/dev/null
for unit in $units; do
    test "$(readlink "/run/systemd/system/$unit" 2>/dev/null || true)" != /dev/null
done
sync
trap - EXIT HUP INT TERM
printf 'RMINSTALLER_STOCK_POLICY_RESTORED\n'
"#;

pub fn remote_op(step: &Step, _current_slot: Slot, lpgpr_dir: &str) -> RemoteOp {
    match step {
        Step::Rebind { .. } => RemoteOp::Exec {
            command: crate::facts::INVENTORY_SCRIPT.into(),
        },
        Step::Download { .. } | Step::VerifyRestoreBackup { .. } => RemoteOp::Local,
        Step::BackupSlot {
            partition,
            size_bytes,
            ..
        } => RemoteOp::ReadBlockDevice {
            partition: partition.clone(),
            byte_count: *size_bytes,
        },
        Step::RestoreInactiveRoot {
            partition,
            size_bytes,
            ..
        } => RemoteOp::StreamToBlockDevice {
            partition: partition.clone(),
            expect_bytes: *size_bytes,
        },
        Step::CloneStockRoot {
            source_partition,
            target_partition,
            size_bytes,
            ..
        } => RemoteOp::CloneBlockDevice {
            source_partition: source_partition.clone(),
            target_partition: target_partition.clone(),
            byte_count: *size_bytes,
        },
        Step::VerifyClonedRoot {
            source_partition,
            target_partition,
            size_bytes,
            ..
        } => RemoteOp::CompareBlockDevices {
            source_partition: source_partition.clone(),
            target_partition: target_partition.clone(),
            byte_count: *size_bytes,
        },
        Step::VerifyRestoredRoot {
            partition,
            size_bytes,
            ..
        } => RemoteOp::HashBlockDevice {
            partition: partition.clone(),
            byte_count: *size_bytes,
        },
        Step::PrepareStock {
            mmc_device,
            stock_slot,
        } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {} {}",
                shell_quote(PREPARE_STOCK_SCRIPT),
                shell_quote(&format!("{lpgpr_dir}/root_part")),
                shell_quote(mmc_device),
                shell_quote(stock_slot.as_str())
            ),
        },
        Step::VerifyInactiveRoot {
            partition,
            base_os,
            kernel_release,
            quill_sha256,
            ..
        } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {} {} {} {}",
                shell_quote(VERIFY_INACTIVE_ROOT_SCRIPT),
                shell_quote(partition),
                shell_quote(base_os),
                shell_quote(kernel_release),
                shell_quote(quill_sha256),
                shell_quote(BOOT_WRITERS_REMOTE_PATH),
            ),
        },
        Step::NormalizeInactiveFilesystem { partition, .. } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {}",
                shell_quote(NORMALIZE_INACTIVE_FILESYSTEM_SCRIPT),
                shell_quote(partition),
            ),
        },
        Step::VerifyInactiveFilesystem { partition, .. } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {}",
                shell_quote(VERIFY_INACTIVE_FILESYSTEM_SCRIPT),
                shell_quote(partition),
            ),
        },
        Step::ComposeAndroidRoot {
            partition,
            payload_sha256,
            enabled_units,
            android_slot_masks,
            ..
        } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {} {} {} {} {} {} {}",
                shell_quote(COMPOSE_ROOT_SCRIPT),
                shell_quote(partition),
                shell_quote(PAYLOAD_REMOTE_PATH),
                shell_quote(payload_sha256),
                shell_quote(BOOT_WRITERS_REMOTE_PATH),
                shell_quote(DEVICE_ENV_REMOTE_PATH),
                shell_quote(&enabled_units.join(" ")),
                shell_quote(lpgpr_dir),
                shell_quote(&android_slot_masks.join(" ")),
            ),
        },
        Step::VerifyComposedRoot {
            partition,
            enabled_units,
            required_paths,
            android_slot_masks,
            ..
        } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {} {} {} {} {}",
                shell_quote(&format!("{VERIFY_PAYLOAD_PERMISSIONS_SCRIPT}\n{VERIFY_COMPOSED_ROOT_SCRIPT}")),
                shell_quote(partition),
                shell_quote(PAYLOAD_MANIFEST_REMOTE_PATH),
                shell_quote(&enabled_units.join(" ")),
                shell_quote(&required_paths.join(" ")),
                shell_quote(lpgpr_dir),
                shell_quote(&android_slot_masks.join(" ")),
            ),
        },
        Step::VerifyInstalledAndroid {
            partition,
            base_os,
            kernel_release,
            quill_sha256,
            enabled_units,
            required_paths,
            android_slot_masks,
            runtime_channel,
            runtime_rootfs_sha256,
            runtime_overlay_sha256,
            data_bytes,
            slotctl_sha256,
            ..
        } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
                shell_quote(&format!("{VERIFY_PAYLOAD_PERMISSIONS_SCRIPT}\n{VERIFY_INSTALLED_ANDROID_SCRIPT}")),
                shell_quote(partition),
                shell_quote(base_os),
                shell_quote(kernel_release),
                shell_quote(quill_sha256),
                shell_quote(PAYLOAD_MANIFEST_REMOTE_PATH),
                shell_quote(&enabled_units.join(" ")),
                shell_quote(&required_paths.join(" ")),
                shell_quote(lpgpr_dir),
                shell_quote(DEVICE_ENV_REMOTE_PATH),
                shell_quote(runtime_channel),
                shell_quote(runtime_rootfs_sha256),
                shell_quote(runtime_overlay_sha256),
                shell_quote(&data_bytes.to_string()),
                shell_quote(slotctl_sha256),
                shell_quote(&android_slot_masks.join(" ")),
            ),
        },
        Step::SettleExistingAndroidStorage {
            destination,
            size_bytes,
            replace,
        } => RemoteOp::Exec {
            command: android_storage_command(
                if *replace { "replace" } else { "check" },
                destination,
                *size_bytes,
                "",
            ),
        },
        Step::CreateAndroidStorage {
            destination,
            size_bytes,
            label,
        } => RemoteOp::Exec {
            command: android_storage_command("create", destination, *size_bytes, label),
        },
        Step::RemoveAndroidRuntime {
            runtime_root,
            delete_user_data,
        } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {}",
                shell_quote(REMOVE_ANDROID_RUNTIME_SCRIPT),
                shell_quote(runtime_root),
                shell_quote(if *delete_user_data { "yes" } else { "no" }),
            ),
        },
        Step::RestoreStockPolicy => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer",
                shell_quote(RESTORE_STOCK_POLICY_SCRIPT)
            ),
        },
        Step::StageSlotTool { destination, .. } => RemoteOp::UploadFile {
            destination: destination.clone(),
            mode: 0o700,
        },
        Step::InstallRuntimeAsset { destination, .. } => RemoteOp::UploadFile {
            destination: destination.clone(),
            mode: 0o600,
        },
        Step::BootAndroid {
            device_family,
            mmc_device,
            stock_slot,
            android_slot,
            slotctl_sha256,
            ..
        } => {
            let stock = stock_slot.as_str();
            let android = android_slot.as_str();
            let select_confirmation = format!("{device_family}:{stock}->{android}");
            let restore_confirmation =
                format!("{device_family}:restore-running:{android}->{stock}");
            let error_path = format!("{lpgpr_dir}/root{android}_errcnt");
            RemoteOp::Exec {
                command: format!(
                    "sh -c {} rm-installer {} {} {} {} {} {} {} {} {}",
                    shell_quote(BOOT_TRANSACTION_SCRIPT),
                    shell_quote(mmc_device),
                    shell_quote(&format!("{lpgpr_dir}/root_part")),
                    shell_quote(stock),
                    shell_quote(android),
                    shell_quote(&select_confirmation),
                    shell_quote(&error_path),
                    shell_quote(slotctl_sha256),
                    shell_quote(&restore_confirmation),
                    shell_quote(&format!("{lpgpr_dir}/boot_flow")),
                ),
            }
        }
        Step::ConfirmAndroidHealthy { android_slot, .. } => RemoteOp::Exec {
            command: format!(
                "sh -c {} rm-installer {} {}",
                shell_quote(CONFIRM_ANDROID_HEALTHY_SCRIPT),
                shell_quote(android_slot.as_str()),
                shell_quote(&format!("{lpgpr_dir}/root_part")),
            ),
        },
        Step::UnmaskUpdater => RemoteOp::Exec {
            command: "set -eu; units='update-engine.service swupdate.service swupdate.socket rm-apply-ota.service'; systemctl unmask $units; systemctl unmask --runtime $units; for unit in $units; do for base in /etc/systemd/system /run/systemd/system; do test \"$(readlink \"$base/$unit\" 2>/dev/null || true)\" != /dev/null; done; done; echo unmasked".into(),
        },
    }
}

pub fn requires_confirmation(step: &Step) -> bool {
    step.is_destructive()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn every_embedded_stock_script_parses_with_posix_sh() {
        for (name, script) in [
            ("prepare-stock", PREPARE_STOCK_SCRIPT),
            ("boot-transaction", BOOT_TRANSACTION_SCRIPT),
            ("verify-inactive", VERIFY_INACTIVE_ROOT_SCRIPT),
            (
                "normalize-inactive-filesystem",
                NORMALIZE_INACTIVE_FILESYSTEM_SCRIPT,
            ),
            (
                "verify-inactive-filesystem",
                VERIFY_INACTIVE_FILESYSTEM_SCRIPT,
            ),
            ("confirm-android-healthy", CONFIRM_ANDROID_HEALTHY_SCRIPT),
            ("compose-root", COMPOSE_ROOT_SCRIPT),
            ("verify-composed", VERIFY_COMPOSED_ROOT_SCRIPT),
            ("verify-installed-android", VERIFY_INSTALLED_ANDROID_SCRIPT),
            ("android-storage", ANDROID_STORAGE_FUNCTIONS),
            ("remove-runtime", REMOVE_ANDROID_RUNTIME_SCRIPT),
            ("restore-stock-policy", RESTORE_STOCK_POLICY_SCRIPT),
        ] {
            let mut child = std::process::Command::new("sh")
                .arg("-n")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(script.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success(), "{name} did not parse");
        }
    }

    #[test]
    fn restart_request_cannot_be_undone_by_the_session_it_ends() {
        let script = BOOT_TRANSACTION_SCRIPT;
        let ignore = script.find("trap '' HUP INT TERM PIPE").unwrap();
        let request = script.find("systemctl --no-block reboot").unwrap();
        let select = script.find("/tmp/rm-slotctl select").unwrap();
        let queued = script.find("RMINSTALLER_REBOOT_QUEUED").unwrap();
        assert!(select < ignore && ignore < request && request < queued);
        // Before the selection an interrupted session still rolls back and ends.
        assert!(script.contains("trap 'rollback; exit 48' HUP INT TERM"));
        assert!(script[request..].contains("    rollback\n    exit 47"));
    }

    #[test]
    fn storage_creation_uses_tools_present_on_reviewed_stock() {
        assert!(ANDROID_STORAGE_FUNCTIONS.contains("dd if=/dev/zero"));
        assert!(!ANDROID_STORAGE_FUNCTIONS.contains("truncate"));
    }

    #[test]
    fn existing_storage_is_repaired_before_it_is_judged() {
        // A read-only check first, a repair only when it fails, then the
        // read-only check again: a sound image is never written.
        let check = ANDROID_STORAGE_FUNCTIONS
            .find("e2fsck -fn \"$destination\"")
            .unwrap();
        let repair = ANDROID_STORAGE_FUNCTIONS.find("e2fsck -fp").unwrap();
        let verify = ANDROID_STORAGE_FUNCTIONS
            .rfind("e2fsck -fn \"$destination\"")
            .unwrap();
        assert!(check < repair && repair < verify);
        assert!(ANDROID_STORAGE_FUNCTIONS
            .contains("storage_base=/home/root/.local/share/remarkable-android\n"));
        assert!(ANDROID_STORAGE_FUNCTIONS.contains("if storage_in_use; then exit 85; fi"));
        for step_mode in ["check", "replace"] {
            let RemoteOp::Exec { command } = remote_op(
                &Step::SettleExistingAndroidStorage {
                    destination:
                        "/home/root/.local/share/remarkable-android/android13/android-data.ext4"
                            .into(),
                    size_bytes: 8,
                    replace: step_mode == "replace",
                },
                Slot::A,
                "",
            ) else {
                panic!("storage settlement must be a remote command");
            };
            assert!(
                command.contains(&format!("rm-installer '{step_mode}' ")),
                "{command}"
            );
            assert!(RemoteOp::Exec { command }.writes_device_state());
        }
    }
}
