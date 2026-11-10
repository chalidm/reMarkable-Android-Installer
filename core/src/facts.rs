// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! What the app knows about the tablet, and the read-only shell that collects it.
//!
//! The inventory script is intentionally one shot and free of any command that
//! can change persistent device or boot state. It transiently mounts the
//! inactive root read-only, with journal replay disabled, to identify an
//! existing installation for the boot-only action. It is embedded as a
//! constant so it can be reviewed in one place and diffed in review.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The A/B root slot. The device has exactly two and always runs one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Slot::A => "a",
            Slot::B => "b",
        }
    }

    /// Root partition for a slot. Fixed by the vendor partition layout:
    /// p1 boot, p2 root_a, p3 root_b, p4 swap, p5 home.
    pub fn root_partition(self, mmc: &str) -> String {
        match self {
            Slot::A => format!("{mmc}p2"),
            Slot::B => format!("{mmc}p3"),
        }
    }

    pub fn parse(text: &str) -> Option<Slot> {
        match text.trim() {
            "a" | "A" => Some(Slot::A),
            "b" | "B" => Some(Slot::B),
            _ => None,
        }
    }
}

/// Read-only inventory. Every line is a `key=value` pair so the parser stays
/// dumb. Nothing here writes persistent state, and nothing here touches lpgpr,
/// mmc bootpart, or partition contents.
pub const INVENTORY_SCRIPT: &str = r#"set -eu
root_state="$(find /sys/devices/platform -type f -name root_part -print -quit)"
test -n "$root_state"
lpgpr="$(dirname "$root_state")"
root_mount_source=
root_mount_major_minor=
root_mount_options=
set -f
while IFS= read -r mount_line; do
    set -- $mount_line
    test "$#" -ge 10 || continue
    test "$5" = / || continue
    root_mount_major_minor="$3"
    root_mount_options="$6"
    mount_tail="${mount_line#* - }"
    test "$mount_tail" != "$mount_line"
    set -- $mount_tail
    test "$#" -ge 3
    root_mount_source="$2"
    break
done </proc/self/mountinfo
set +f
test -n "$root_mount_source"
root_source="$(readlink -f "$root_mount_source" 2>/dev/null || true)"
case "$root_source" in
    /dev/mmcblk*p2|/dev/mmcblk*p3) ;;
    *) root_source="$(sed -n 's/.* root=\([^ ]*\).*/\1/p' /proc/cmdline)" ;;
esac
case "$root_source" in /dev/mmcblk*p2|/dev/mmcblk*p3) ;; *) exit 31 ;; esac
root_name="${root_source#/dev/}"
test -b "$root_source"
test "$(cat "/sys/class/block/$root_name/dev")" = "$root_mount_major_minor"
mmc="${root_source%p?}"
mmc_name="${mmc#/dev/}"
emit() { printf '%s=%s\n' "$1" "$2"; }
emit model "$(tr -d '\0' < /sys/firmware/devicetree/base/model)"
emit compatible "$(tr -d '\0' < /sys/firmware/devicetree/base/compatible | tr ',' ',')"
emit os_version "$(sed -n 's/^IMG_VERSION=//p' /etc/os-release | tr -d '\"')"
emit kernel_release "$(uname -r)"
emit quill_library_sha256 "$(sha256sum /usr/lib/plugins/scenegraph/libqsgepaper.so | cut -d' ' -f1)"
emit root_source "$root_source"
case ",$root_mount_options," in *,ro,*) emit root_read_only yes ;; *) emit root_read_only no ;; esac
emit mmc_device "$mmc"
emit serial_hash "$(sha256sum "/sys/class/block/$mmc_name/device/cid" | cut -d' ' -f1)"
emit running_slot "$(cat "$root_state")"
boot_part="$(tr -d '\n' < "/sys/class/block/$mmc_name/device/boot_part")"
case "$boot_part" in 1) emit selected_slot a ;; 2) emit selected_slot b ;; *) emit selected_slot unknown ;; esac
emit root_a_errors "$(cat "$lpgpr/roota_errcnt")"
emit root_b_errors "$(cat "$lpgpr/rootb_errcnt")"
emit swu_status "$(cat "$lpgpr/swu_status")"
emit swu_applied "$(cat "$lpgpr/swu_applied")"
emit boot_flow "$(cat "$lpgpr/boot_flow")"
emit secure_boot "$(cat "$lpgpr/secboot")"
battery_supply=
for supply in /sys/class/power_supply/*; do
    test -r "$supply/type" || continue
    test "$(cat "$supply/type")" = Battery || continue
    battery_supply="$supply"
    break
done
emit battery_percent "$(test -n "$battery_supply" && cat "$battery_supply/capacity" 2>/dev/null || echo 0)"
emit battery_status "$(test -n "$battery_supply" && cat "$battery_supply/status" 2>/dev/null || echo Unknown)"
# -kP, not -B1: the stock userland is BusyBox, whose df has no -B. POSIX -kP
# prints 1024-byte blocks everywhere, so multiply back to bytes in awk.
emit home_free_bytes "$(df -kP /home | awk 'NR==2 {printf "%.0f", $4 * 1024}')"
reusable_data_channel=
reusable_data_bytes=0
for reusable_data in /home/root/.local/share/remarkable-android/*/android-data.ext4; do
    test -f "$reusable_data" || continue
    reusable_data_stat="$(stat -c '%s:%u:%g:%a' "$reusable_data" 2>/dev/null || true)"
    case "$reusable_data_stat" in
        *:0:0:600)
            reusable_data_bytes="${reusable_data_stat%%:*}"
            case "$reusable_data_bytes" in
                ''|*[!0-9]*) reusable_data_bytes=0 ;;
                *) reusable_data_channel="${reusable_data%/android-data.ext4}"; reusable_data_channel="${reusable_data_channel##*/}" ;;
            esac
            ;;
    esac
    test -n "$reusable_data_channel" && break
done
emit reusable_android_data_channel "$reusable_data_channel"
emit reusable_android_data_bytes "$reusable_data_bytes"
block_bytes() { awk '{printf "%.0f", $1 * 512}' "/sys/class/block/${1#/dev/}/size"; }
emit root_a_bytes "$(block_bytes "${mmc}p2")"
emit root_b_bytes "$(block_bytes "${mmc}p3")"
is_mounted() {
    block_major_minor="$(cat "/sys/class/block/${1#/dev/}/dev")"
    while IFS= read -r mounted_line; do
        set -- $mounted_line
        test "$#" -ge 3 || continue
        test "$3" = "$block_major_minor" && return 0
    done </proc/self/mountinfo
    return 1
}
emit root_a_mounted "$(is_mounted "${mmc}p2" && echo yes || echo no)"
emit root_b_mounted "$(is_mounted "${mmc}p3" && echo yes || echo no)"
# Identify a previously installed Android host without trusting or modifying it.
# The inactive filesystem is mounted read-only with journal replay disabled and
# is always unmounted before inventory returns. Exact payload/runtime hashes are
# checked later by the dedicated boot plan; this probe only lets the shells
# select the signed release that should perform that verification.
case "$(cat "$root_state")" in
    a) inactive_root="${mmc}p3" ;;
    b) inactive_root="${mmc}p2" ;;
    *) exit 32 ;;
esac
probe="/tmp/rm-installer-inactive-probe.$$"
inactive_present=no
inactive_os=
inactive_quill=
inactive_runtime_channel=
inactive_release_id=
inactive_stock_slot=
inactive_android_slot=
inactive_device_family=
if ! is_mounted "$inactive_root"; then
    umask 077
    mkdir "$probe"
    probe_mounted=no
    cleanup_probe() {
        status=$?
        trap - EXIT HUP INT TERM
        if test "$probe_mounted" = yes; then
            umount "$probe" 2>/dev/null || :
        fi
        rmdir "$probe" 2>/dev/null || :
        exit "$status"
    }
    trap cleanup_probe EXIT HUP INT TERM
    if mount -o ro,noload "$inactive_root" "$probe" 2>/dev/null; then
        probe_mounted=yes
        inactive_env="$probe/etc/remarkable-android/device.env"
        if test -f "$inactive_env" && test -f "$probe/etc/os-release" && \
           test -f "$probe/usr/lib/plugins/scenegraph/libqsgepaper.so" && \
           { test -f "$probe/boot/fitImage" || test -f "$probe/boot/fitImage.ahab"; } && \
           test -x "$probe/usr/bin/runc" && \
           test -x "$probe/usr/lib/remarkable-android/ack-android-boot"; then
            inactive_present=yes
            inactive_os="$(sed -n 's/^IMG_VERSION=//p' "$probe/etc/os-release" | tr -d '\"' | tail -n1)"
            inactive_quill="$(sha256sum "$probe/usr/lib/plugins/scenegraph/libqsgepaper.so" 2>/dev/null | cut -d' ' -f1)"
            # Never source an unverified inactive-root file. Accept only the
            # installer renderer's single-quoted safe tokens (plus the older
            # image builder's unquoted form) and return the value without its
            # syntax quotes.
            inactive_runtime_channel="$(sed -n \
                "s/^RM_ANDROID_RUNTIME_CHANNEL='\\([A-Za-z0-9._-]*\\)'$/\\1/p; s/^RM_ANDROID_RUNTIME_CHANNEL=\\([A-Za-z0-9._-]*\\)$/\\1/p" \
                "$inactive_env" | tail -n1)"
            inactive_release_id="$(sed -n \
                "s/^RM_ANDROID_RELEASE_ID='\\([A-Za-z0-9._-]*\\)'$/\\1/p; s/^RM_ANDROID_RELEASE_ID=\\([A-Za-z0-9._-]*\\)$/\\1/p" \
                "$inactive_env" | tail -n1)"
            inactive_stock_slot="$(sed -n \
                "s/^RM_STOCK_SLOT='\\([ab]\\)'$/\\1/p; s/^RM_STOCK_SLOT=\\([ab]\\)$/\\1/p" \
                "$inactive_env" | tail -n1)"
            inactive_android_slot="$(sed -n \
                "s/^RM_ANDROID_SLOT='\\([ab]\\)'$/\\1/p; s/^RM_ANDROID_SLOT=\\([ab]\\)$/\\1/p" \
                "$inactive_env" | tail -n1)"
            inactive_device_family="$(sed -n \
                "s/^RM_DEVICE_FAMILY='\\([A-Za-z0-9._-]*\\)'$/\\1/p; s/^RM_DEVICE_FAMILY=\\([A-Za-z0-9._-]*\\)$/\\1/p" \
                "$inactive_env" | tail -n1)"
        fi
        umount "$probe"
        probe_mounted=no
    fi
    rmdir "$probe" 2>/dev/null || true
    trap - EXIT HUP INT TERM
fi
emit inactive_android_present "$inactive_present"
emit inactive_android_os_version "$inactive_os"
emit inactive_android_quill_sha256 "$inactive_quill"
emit inactive_android_runtime_channel "$inactive_runtime_channel"
emit inactive_android_release_id "$inactive_release_id"
emit inactive_android_stock_slot "$inactive_stock_slot"
emit inactive_android_slot "$inactive_android_slot"
emit inactive_android_device_family "$inactive_device_family"
all_update_units_masked=yes
for unit in update-engine.service swupdate.service swupdate.socket rm-apply-ota.service; do
    if ! test -L "/run/systemd/system/$unit" || test "$(readlink "/run/systemd/system/$unit")" != /dev/null; then
        all_update_units_masked=no
    fi
done
emit updater_runtime_masked "$all_update_units_masked"
emit android_present "$(test -d /usr/lib/remarkable-android && echo yes || echo no)"
auto_update="$(awk '
$0 == "[General]" { in_general=1; next }
in_general && /^\[/ { exit }
in_general && /^AutoUpdate=/ { sub(/^AutoUpdate=/, ""); print }
' /home/root/.config/remarkable/xochitl.conf 2>/dev/null | tail -n1)"
emit auto_update_enabled "$(test "$auto_update" = false && echo no || echo yes)"
emit xovi_autostart_present "$(test -e /etc/systemd/system/xovi-boot.service && echo yes || echo no)"
emit xovi_kill_switch "$(test -e /home/root/.xovi-boot/disable && echo yes || echo no)"
commands=
for command in awk busctl cat chmod chown cp cut dd dirname e2fsck find grep ip ln mkdir mkfs.ext4 modprobe mount mv readlink rm rmdir sed sha256sum sleep stat sync sysctl systemctl systemd-inhibit tail tar tr umount wpa_cli; do
    found="$(command -v "$command" 2>/dev/null || true)"
    test -n "$found" || continue
    commands="${commands}${commands:+,}${command}"
done
emit runtime_commands "$commands"
emit lpgpr_dir "$lpgpr"
"#;

/// Everything the rules operate on. Constructed only by parsing INVENTORY_SCRIPT
/// output, so the rules can be exercised in tests without a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFacts {
    pub model: String,
    pub compatible: String,
    pub os_version: String,
    pub kernel_release: String,
    pub quill_library_sha256: String,
    pub root_source: String,
    pub root_read_only: bool,
    pub mmc_device: String,
    /// sha256 of the eMMC CID. Binds a backup and a plan to one physical unit.
    pub serial_hash: String,
    pub running_slot: Slot,
    pub selected_slot: Slot,
    pub root_a_errors: u32,
    pub root_b_errors: u32,
    pub swu_status: u32,
    pub swu_applied: u32,
    pub boot_flow: String,
    pub secure_boot_unlocked: bool,
    pub battery_percent: u32,
    pub battery_charging: bool,
    pub home_free_bytes: u64,
    /// An existing userdata image whose basic retention contract (regular
    /// file, root:root, mode 0600) passed inventory. The create step still
    /// runs read-only e2fsck before it keeps the file.
    #[serde(default)]
    pub reusable_android_data_channel: String,
    #[serde(default)]
    pub reusable_android_data_bytes: u64,
    pub root_a_bytes: u64,
    pub root_b_bytes: u64,
    pub root_a_mounted: bool,
    pub root_b_mounted: bool,
    pub updater_runtime_masked: bool,
    /// True when the *running* root is an Android host rather than stock.
    pub android_running: bool,
    /// Read-only identification of this project's host on the inactive slot.
    /// These fields choose a signed release for the boot-only flow; execution
    /// still verifies every payload/runtime digest before selecting the slot.
    #[serde(default)]
    pub inactive_android_present: bool,
    #[serde(default)]
    pub inactive_android_os_version: String,
    #[serde(default)]
    pub inactive_android_quill_sha256: String,
    #[serde(default)]
    pub inactive_android_runtime_channel: String,
    #[serde(default)]
    pub inactive_android_release_id: String,
    #[serde(default)]
    pub inactive_android_stock_slot: Option<Slot>,
    #[serde(default)]
    pub inactive_android_slot: Option<Slot>,
    #[serde(default)]
    pub inactive_android_device_family: String,
    pub auto_update_enabled: bool,
    pub xovi_autostart_present: bool,
    pub xovi_kill_switch: bool,
    pub runtime_commands: Vec<String>,
    pub lpgpr_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

fn required<'a>(values: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, ParseError> {
    values
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| ParseError(format!("inventory is missing '{key}'")))
}

fn number(values: &BTreeMap<String, String>, key: &str) -> Result<u64, ParseError> {
    required(values, key)?
        .trim()
        .parse::<u64>()
        .map_err(|_| ParseError(format!("inventory field '{key}' is not a number")))
}

fn number32(values: &BTreeMap<String, String>, key: &str) -> Result<u32, ParseError> {
    u32::try_from(number(values, key)?)
        .map_err(|_| ParseError(format!("inventory field '{key}' is outside the u32 range")))
}

fn yes_no(values: &BTreeMap<String, String>, key: &str) -> Result<bool, ParseError> {
    match required(values, key)? {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => Err(ParseError(format!(
            "inventory field '{key}' is neither yes nor no"
        ))),
    }
}

const INVENTORY_KEYS: &[&str] = &[
    "model",
    "compatible",
    "os_version",
    "kernel_release",
    "quill_library_sha256",
    "root_source",
    "root_read_only",
    "mmc_device",
    "serial_hash",
    "running_slot",
    "selected_slot",
    "root_a_errors",
    "root_b_errors",
    "swu_status",
    "swu_applied",
    "boot_flow",
    "secure_boot",
    "battery_percent",
    "battery_status",
    "home_free_bytes",
    "reusable_android_data_channel",
    "reusable_android_data_bytes",
    "root_a_bytes",
    "root_b_bytes",
    "root_a_mounted",
    "root_b_mounted",
    "updater_runtime_masked",
    "android_present",
    "inactive_android_present",
    "inactive_android_os_version",
    "inactive_android_quill_sha256",
    "inactive_android_runtime_channel",
    "inactive_android_release_id",
    "inactive_android_stock_slot",
    "inactive_android_slot",
    "inactive_android_device_family",
    "auto_update_enabled",
    "xovi_autostart_present",
    "xovi_kill_switch",
    "runtime_commands",
    "lpgpr_dir",
];

impl DeviceFacts {
    pub fn parse(output: &str) -> Result<DeviceFacts, ParseError> {
        let mut values = BTreeMap::new();
        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(ParseError(format!(
                    "inventory contains a malformed line: {line:?}"
                )));
            };
            let key = key.trim();
            if !INVENTORY_KEYS.contains(&key) {
                return Err(ParseError(format!(
                    "inventory contains an unexpected field '{key}'"
                )));
            }
            if values
                .insert(key.to_string(), value.trim().to_string())
                .is_some()
            {
                return Err(ParseError(format!(
                    "inventory contains duplicate field '{key}'"
                )));
            }
        }

        let running = Slot::parse(required(&values, "running_slot")?)
            .ok_or_else(|| ParseError("running slot is neither a nor b".into()))?;
        let selected = Slot::parse(required(&values, "selected_slot")?)
            .ok_or_else(|| ParseError("selected slot is neither a nor b".into()))?;

        let mmc_device = required(&values, "mmc_device")?;
        if mmc_device != "/dev/mmcblk0" {
            return Err(ParseError(format!(
                "inventory names unsupported eMMC device '{mmc_device}'"
            )));
        }
        let root_source = required(&values, "root_source")?;
        if !matches!(root_source, "/dev/mmcblk0p2" | "/dev/mmcblk0p3") {
            return Err(ParseError(format!(
                "inventory names unsupported root device '{root_source}'"
            )));
        }
        let lpgpr_dir = required(&values, "lpgpr_dir")?;
        if !lpgpr_dir.starts_with("/sys/devices/platform/")
            || lpgpr_dir.contains("..")
            || !lpgpr_dir.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | '@' | ':')
            })
        {
            return Err(ParseError("inventory has an unsafe LPGPR path".into()));
        }
        let secure_boot = required(&values, "secure_boot")?;
        if !matches!(secure_boot, "unlocked" | "locked") {
            return Err(ParseError(
                "inventory secure_boot is neither unlocked nor locked".into(),
            ));
        }

        Ok(DeviceFacts {
            model: required(&values, "model")?
                .trim_end_matches(',')
                .to_string(),
            compatible: required(&values, "compatible")?
                .trim_end_matches(',')
                .to_string(),
            os_version: required(&values, "os_version")?.to_string(),
            kernel_release: required(&values, "kernel_release")?.to_string(),
            quill_library_sha256: required(&values, "quill_library_sha256")?.to_string(),
            root_source: root_source.to_string(),
            root_read_only: yes_no(&values, "root_read_only")?,
            mmc_device: mmc_device.to_string(),
            serial_hash: required(&values, "serial_hash")?.to_string(),
            running_slot: running,
            selected_slot: selected,
            root_a_errors: number32(&values, "root_a_errors")?,
            root_b_errors: number32(&values, "root_b_errors")?,
            swu_status: number32(&values, "swu_status")?,
            swu_applied: number32(&values, "swu_applied")?,
            boot_flow: required(&values, "boot_flow")?.to_string(),
            secure_boot_unlocked: secure_boot == "unlocked",
            battery_percent: number32(&values, "battery_percent")?,
            battery_charging: matches!(
                required(&values, "battery_status")?.trim(),
                "Charging" | "Full"
            ),
            home_free_bytes: number(&values, "home_free_bytes")?,
            reusable_android_data_channel: required(&values, "reusable_android_data_channel")?
                .to_string(),
            reusable_android_data_bytes: number(&values, "reusable_android_data_bytes")?,
            root_a_bytes: number(&values, "root_a_bytes")?,
            root_b_bytes: number(&values, "root_b_bytes")?,
            root_a_mounted: yes_no(&values, "root_a_mounted")?,
            root_b_mounted: yes_no(&values, "root_b_mounted")?,
            updater_runtime_masked: yes_no(&values, "updater_runtime_masked")?,
            android_running: yes_no(&values, "android_present")?,
            inactive_android_present: yes_no(&values, "inactive_android_present")?,
            inactive_android_os_version: required(&values, "inactive_android_os_version")?
                .to_string(),
            inactive_android_quill_sha256: required(&values, "inactive_android_quill_sha256")?
                .to_string(),
            inactive_android_runtime_channel: required(
                &values,
                "inactive_android_runtime_channel",
            )?
            .to_string(),
            inactive_android_release_id: required(&values, "inactive_android_release_id")?
                .to_string(),
            inactive_android_stock_slot: Slot::parse(required(
                &values,
                "inactive_android_stock_slot",
            )?),
            inactive_android_slot: Slot::parse(required(&values, "inactive_android_slot")?),
            inactive_android_device_family: values
                .get("inactive_android_device_family")
                .cloned()
                .unwrap_or_default(),
            auto_update_enabled: yes_no(&values, "auto_update_enabled")?,
            xovi_autostart_present: yes_no(&values, "xovi_autostart_present")?,
            xovi_kill_switch: yes_no(&values, "xovi_kill_switch")?,
            runtime_commands: required(&values, "runtime_commands")?
                .split(',')
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect(),
            lpgpr_dir: lpgpr_dir.to_string(),
        })
    }

    /// The slot the installer may write. Never the one currently running: the
    /// running stock root is the user's escape hatch and stays untouched.
    pub fn target_slot(&self) -> Slot {
        self.running_slot.other()
    }

    pub fn target_errors(&self) -> u32 {
        match self.target_slot() {
            Slot::A => self.root_a_errors,
            Slot::B => self.root_b_errors,
        }
    }

    pub fn root_bytes(&self, slot: Slot) -> u64 {
        match slot {
            Slot::A => self.root_a_bytes,
            Slot::B => self.root_b_bytes,
        }
    }

    pub fn root_mounted(&self, slot: Slot) -> bool {
        match slot {
            Slot::A => self.root_a_mounted,
            Slot::B => self.root_b_mounted,
        }
    }

    pub fn is_paper_pro(&self) -> bool {
        self.model.trim() == "reMarkable Ferrari" && self.compatible.contains("fsl,imx8mm")
    }

    pub fn is_paper_pro_move(&self) -> bool {
        self.model.trim() == "reMarkable Chiappa" && self.compatible.contains("fsl,imx93")
    }

    pub fn device_family(&self) -> Option<&'static str> {
        if self.is_paper_pro() {
            Some("ferrari")
        } else if self.is_paper_pro_move() {
            Some("chiappa")
        } else {
            None
        }
    }

    pub fn marketing_name(&self) -> Option<&'static str> {
        match self.device_family() {
            Some("ferrari") => Some("reMarkable Paper Pro"),
            Some("chiappa") => Some("reMarkable Paper Pro Move"),
            _ => None,
        }
    }
}
