// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! The published release index the app downloads before anything else.
//!
//! Each release names the exact stock OS it was built from. That is not
//! cosmetic: the Android host inherits the stock userspace and the vendor
//! e-paper library from that base, and the library's ABI does change between
//! releases (3.28.0.164 removed the content-map argument from the vendor swap
//! entirely). Installing an image onto a device whose stock differs from its
//! base is therefore refused, and the app offers the update path instead.

use crate::facts::DeviceFacts;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// Where a published artifact is fetched from. For a local artifact this
    /// is the file's own name, carried only so the UI has something to show.
    pub url: String,
    /// Lowercase hex sha256. Verified after download and again after writing.
    pub sha256: String,
    pub size_bytes: u64,
    /// A file already on this computer, chosen through the app's file picker.
    /// Only a locally assembled index may carry one: [`ReleaseIndex::parse`]
    /// rejects the field outright, so a manifest arriving over the network can
    /// never aim the installer at a path on the user's disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<PathBuf>,
}

/// Compile-time distribution boundary used by desktop and CLI binaries.
///
/// This is intentionally not serialized into the catalog and is never a UI
/// preference: the executable decides which release-directory namespace it
/// trusts. Production binaries accept ordinary directories. Test binaries use
/// explicit test entries when present and otherwise retarget an authenticated
/// production entry to its deterministic sibling directory ending in `-test`;
/// signed sizes and digests remain unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DistributionMode {
    Production,
    Test,
}

impl DistributionMode {
    /// Resolve an `option_env!` value during constant evaluation. Keeping this
    /// const makes a misspelled packaging mode a compile failure rather than a
    /// binary that panics only when a tester opens it.
    pub const fn from_compile_value(value: Option<&str>) -> Self {
        const fn equal(left: &str, right: &str) -> bool {
            let left = left.as_bytes();
            let right = right.as_bytes();
            if left.len() != right.len() {
                return false;
            }
            let mut index = 0;
            while index < left.len() {
                if left[index] != right[index] {
                    return false;
                }
                index += 1;
            }
            true
        }

        match value {
            None => Self::Production,
            Some(value) if equal(value, "production") => Self::Production,
            Some(value) if equal(value, "test") => Self::Test,
            Some(_) => panic!("RM_INSTALLER_DISTRIBUTION_MODE must be 'production' or 'test'"),
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "production" => Ok(Self::Production),
            "test" => Ok(Self::Test),
            _ => Err(format!(
                "unknown installer distribution mode '{value}'; expected 'production' or 'test'"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Test => "test",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// Human label, e.g. "Android 13 - 2026.08".
    pub name: String,
    /// Installer release identifier, e.g. "android13-rqmi-public-test-2026-08".
    pub id: String,
    /// The exact stock IMG_VERSION this image was built from.
    pub requires_base_os: String,
    /// Exact stock kernel and vendor display ABI used to build the image.
    /// IMG_VERSION alone is not a sufficient compatibility boundary.
    pub requires_kernel_release: String,
    pub requires_quill_sha256: String,
    /// Exact hardware family: "ferrari" (Paper Pro) or "chiappa" (Move).
    pub device: String,
    /// The Android host payload: kernel FIT, host daemons, runc, module tree
    /// and units. Composed onto a verified copy of the tablet's running stock
    /// root rather than shipped as a whole root image, because a built image
    /// contains the vendor's userspace and is not ours to redistribute.
    pub host_payload: Artifact,
    /// Exact checksum list of the stock boot-writing units this payload was
    /// reviewed against, for the baseline named by `requires_base_os`. The
    /// composition refuses to run if the freshly seeded base's writer set
    /// differs.
    pub boot_writers: Artifact,
    /// Container base layer, installed under encrypted /home.
    pub runtime_rootfs: Artifact,
    /// Device-specific Android overlay layer, installed under encrypted /home.
    pub runtime_overlay: Artifact,
    /// Size of the Android userdata filesystem, created on the tablet with
    /// mkfs.ext4. An empty 8 GiB image is not worth transferring.
    pub data_bytes: u64,
    /// Where this release's runtime layers live under the encrypted home, e.g.
    /// "android13". Carried per release so a later Android generation does not
    /// need an installer change to sit beside this one.
    pub runtime_channel: String,
    /// The host units the composed root enables, and the paths that must exist
    /// in it before the slot may be booted. Both describe the payload, so the
    /// payload's release states them: a payload that gains a service ships a
    /// release that says so, rather than requiring a new installer build.
    pub enabled_units: Vec<String>,
    pub required_paths: Vec<String>,
    /// Stock units that exist only on this release's stock base and must be
    /// masked on the Android slot in addition to the fixed set every base
    /// shares (for example a vendor unit that reboots on its own). Stated by
    /// the release so that a stock release which adds such a unit needs a new
    /// payload and catalog, not a new installer. Empty for bases that need
    /// nothing beyond the fixed set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub android_slot_masks: Vec<String>,
    /// The audited AArch64 slot tool. Selecting a slot means both the lpgpr
    /// root_part field and the eMMC EXT_CSD partition config, because the two
    /// boot areas hold different bootloaders. Rather than reimplement that in a
    /// new program, the installer ships the same binary the project already
    /// uses, which refuses to act unless the caller states the current slot and
    /// passes a matching confirmation token.
    pub slotctl: Artifact,
    /// Exact corresponding source for the GPL/LGPL binaries carried by this
    /// release. It is not part of an installation download, but published
    /// indexes must authenticate its public URL, digest, and size so every
    /// recipient can obtain the source without asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corresponding_source: Option<Artifact>,
    /// Build-time half of `/etc/remarkable-android/device.env`: Android
    /// version, container network, GPU mode and the like. The installer merges
    /// in the values only the live tablet can supply (eMMC device, lpgpr path,
    /// and the stock/Android slot pairing).
    #[serde(default)]
    pub device_env: BTreeMap<String, String>,
    #[serde(default)]
    pub notes: String,
}

impl Release {
    pub(crate) fn installation_artifacts(&self) -> [&Artifact; 5] {
        [
            &self.host_payload,
            &self.boot_writers,
            &self.runtime_rootfs,
            &self.runtime_overlay,
            &self.slotctl,
        ]
    }

    /// Classify the one immutable directory that contains every artifact used
    /// to install this release. Corresponding source is deliberately excluded:
    /// licence compliance requires it to remain available independently even
    /// after a test runtime directory is withdrawn.
    pub fn distribution_mode(&self) -> Option<DistributionMode> {
        fn artifact_parent(artifact: &Artifact) -> Option<(String, String)> {
            let parsed = url::Url::parse(&artifact.url).ok()?;
            if parsed.scheme() != "https"
                || parsed.host_str().is_none()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return None;
            }
            let path = parsed.path();
            let parent_end = path.rfind('/')?;
            let parent_path = &path[..parent_end];
            let directory = parent_path.rsplit('/').next()?;
            if directory.is_empty()
                || !directory.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_')
                })
            {
                return None;
            }
            Some((
                format!("{}{}", parsed.origin().ascii_serialization(), parent_path),
                directory.to_string(),
            ))
        }

        let mut artifacts = self.installation_artifacts().into_iter();
        let (expected_parent, directory) = artifact_parent(artifacts.next()?)?;
        if !artifacts.all(|artifact| {
            artifact_parent(artifact).is_some_and(|(parent, candidate)| {
                parent == expected_parent && candidate == directory
            })
        }) {
            return None;
        }
        Some(if directory.ends_with("-test") {
            DistributionMode::Test
        } else {
            DistributionMode::Production
        })
    }

    /// Point an authenticated production release at its withdrawable test
    /// sibling. Only the final parent directory changes; filenames, origin,
    /// signed sizes and signed digests remain untouched. The corresponding
    /// source URL is deliberately not part of the runtime test namespace.
    fn into_test_sibling(mut self) -> Option<Self> {
        if self.distribution_mode() != Some(DistributionMode::Production) {
            return None;
        }
        for artifact in [
            &mut self.host_payload,
            &mut self.boot_writers,
            &mut self.runtime_rootfs,
            &mut self.runtime_overlay,
            &mut self.slotctl,
        ] {
            let parsed = url::Url::parse(&artifact.url).ok()?;
            let path = parsed.path();
            let filename_separator = path.rfind('/')?;
            let parent_path = &path[..filename_separator];
            let filename = &path[filename_separator..];
            artifact.url = format!(
                "{}{}-test{}",
                parsed.origin().ascii_serialization(),
                parent_path,
                filename
            );
        }
        (self.distribution_mode() == Some(DistributionMode::Test)).then_some(self)
    }

    /// Bytes that must be free under /home for the runtime layers plus growth
    /// headroom. The userdata filesystem is created on the tablet rather than
    /// uploaded, but it still occupies its full size once made, so it is
    /// charged here in full.
    pub fn required_home_bytes(&self) -> u64 {
        self.runtime_rootfs
            .size_bytes
            .saturating_add(self.runtime_overlay.size_bytes)
            .saturating_add(self.data_bytes)
            .saturating_add(3 * 1024 * 1024 * 1024)
    }

    /// Free bytes still needed for this install. A correctly owned, exact-size
    /// userdata image in the release's channel is retained rather than
    /// allocated again. Its filesystem is repaired and checked as the first
    /// write of the plan; if it cannot be repaired the install stops there
    /// instead of replacing user data, which only the user can choose.
    pub fn required_free_home_bytes(&self, facts: &DeviceFacts) -> u64 {
        let reusable = facts.reusable_android_data_channel == self.runtime_channel
            && facts.reusable_android_data_bytes == self.data_bytes;
        self.required_home_bytes()
            .saturating_sub(if reusable { self.data_bytes } else { 0 })
    }

    pub fn total_download_bytes(&self) -> u64 {
        self.host_payload
            .size_bytes
            .saturating_add(self.boot_writers.size_bytes)
            .saturating_add(self.runtime_rootfs.size_bytes)
            .saturating_add(self.runtime_overlay.size_bytes)
            .saturating_add(self.slotctl.size_bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseIndex {
    /// Schema version. The app refuses anything it does not understand rather
    /// than guessing at fields it cannot validate.
    pub schema: u32,
    pub releases: Vec<Release>,
}

/// Signed envelope downloaded by public installer builds. The exact payload
/// bytes are base64-encoded and signed, avoiding any dependency on JSON
/// canonicalization rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseIndex {
    pub signature_schema: u32,
    /// Monotonically increasing publisher-controlled catalog generation.
    /// The installer remembers the highest generation it has authenticated,
    /// so a compromised host cannot roll it back to older signed metadata.
    pub sequence: u64,
    /// Validity is signed along with the payload. A compromised mirror can
    /// therefore cause an outage, but it cannot keep replaying a withdrawn
    /// catalog indefinitely.
    pub issued_unix: u64,
    pub expires_unix: u64,
    pub payload_base64: String,
    pub signatures: Vec<ReleaseSignature>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSignature {
    pub key_id: String,
    pub signature_base64: String,
}

impl SignedReleaseIndex {
    /// Domain-separated bytes authenticated by Ed25519. Length-prefixing the
    /// variable fields avoids ambiguous concatenations, and signing the key
    /// freshness metadata prevents an untrusted host from rewriting any part
    /// of the trust decision around an otherwise valid payload. Every signer
    /// authenticates the same bytes; the compiled trust policy supplies the
    /// threshold and active key set.
    pub fn signing_message(&self, payload: &[u8]) -> Vec<u8> {
        const CONTEXT: &[u8] = b"reMarkable-Android/release-index/v3\0";
        let mut message = Vec::with_capacity(CONTEXT.len() + 4 + 8 * 4 + payload.len());
        message.extend_from_slice(CONTEXT);
        message.extend_from_slice(&self.signature_schema.to_be_bytes());
        message.extend_from_slice(&self.sequence.to_be_bytes());
        message.extend_from_slice(&self.issued_unix.to_be_bytes());
        message.extend_from_slice(&self.expires_unix.to_be_bytes());
        message.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        message.extend_from_slice(payload);
        message
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogTrustPolicy {
    pub minimum_sequence: u64,
    pub now_unix: u64,
}

impl CatalogTrustPolicy {
    pub fn current(minimum_sequence: u64) -> Result<Self, ManifestError> {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| {
                ManifestError::Authentication(
                    "computer clock is earlier than the Unix epoch".into(),
                )
            })?
            .as_secs();
        Ok(Self {
            minimum_sequence,
            now_unix,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedReleaseIndex {
    pub index: ReleaseIndex,
    pub key_ids: Vec<String>,
    pub sequence: u64,
    pub issued_unix: u64,
    pub expires_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedReleaseKey {
    pub id: String,
    pub public_key_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedReleaseKeys {
    pub schema: u32,
    /// Minimum number of distinct active keys that must authenticate a catalog.
    pub threshold: u32,
    pub keys: Vec<TrustedReleaseKey>,
    #[serde(default)]
    pub revoked: Vec<String>,
}

pub const SIGNATURE_SCHEMA: u32 = 3;
const CATALOG_CLOCK_SKEW_SECONDS: u64 = 24 * 60 * 60;

pub const SUPPORTED_SCHEMA: u32 = 5;
const MAX_ARTIFACT_BYTES: u64 = 32 * 1024 * 1024 * 1024;
const MAX_DATA_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Validate the complete release-trust set independently of a catalog. Build
/// configuration uses this so a malformed Ed25519 key cannot reach a shipped
/// installer and fail only when its first catalog is loaded.
pub fn validate_trusted_release_keys(trusted: &TrustedReleaseKeys) -> Result<(), ManifestError> {
    if trusted.schema != 2 {
        return Err(ManifestError::Authentication(format!(
            "unsupported trusted-key schema {}",
            trusted.schema
        )));
    }
    if trusted.threshold < 2 || trusted.threshold as usize > trusted.keys.len() {
        return Err(ManifestError::Authentication(
            "trusted-key threshold must require at least two active keys and may not exceed the active key count"
                .into(),
        ));
    }
    let mut known_ids = BTreeSet::new();
    let mut known_key_material = BTreeSet::new();
    for key in &trusted.keys {
        if key.id.is_empty()
            || !key
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            || !known_ids.insert(key.id.as_str())
        {
            return Err(ManifestError::Authentication(
                "trusted-key set contains an unsafe or duplicate active key id".into(),
            ));
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&key.public_key_base64)
            .map_err(|_| ManifestError::Authentication("trusted key is not valid base64".into()))?;
        let bytes: [u8; 32] = decoded
            .try_into()
            .map_err(|_| ManifestError::Authentication("trusted key is not 32 bytes".into()))?;
        if !known_key_material.insert(bytes) {
            return Err(ManifestError::Authentication(
                "trusted-key set contains duplicate active public key material".into(),
            ));
        }
        VerifyingKey::from_bytes(&bytes).map_err(|_| {
            ManifestError::Authentication("trusted key is not valid Ed25519".into())
        })?;
    }
    let mut revoked_ids = BTreeSet::new();
    if trusted.revoked.iter().any(|id| {
        id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            || !revoked_ids.insert(id.as_str())
            || known_ids.contains(id.as_str())
    }) {
        return Err(ManifestError::Authentication(
            "trusted-key set contains an unsafe, duplicate, or still-active revoked key id".into(),
        ));
    }
    if trusted.keys.len() > 16 || trusted.revoked.len() > 64 {
        return Err(ManifestError::Authentication(
            "trusted-key set exceeds its bounded key count".into(),
        ));
    }
    Ok(())
}

/// What a locally assembled release assumes about its payload. A loose set of
/// files picked from disk carries no manifest to state these, so the shells
/// fall back to the compiled default target. Kept here rather than in a shell
/// so the GUI and the published example index cannot disagree.
pub const DEFAULT_RUNTIME_CHANNEL: &str = "android13";

const REQUIRED_DEVICE_ENV: [&str; 16] = [
    "RM_DEVICE_FAMILY",
    "RM_ANDROID_VERSION",
    "RM_ANDROID_SDK",
    "RM_ANDROID_DEVICE_NAME",
    "RM_ANDROID_KERNEL_RELEASE",
    "RM_ANDROID_RUNTIME_CHANNEL",
    "RM_ANDROID_DATA_BYTES",
    "RM_ANDROID_NETWORK",
    "RM_ANDROID_HOST_ADDRESS",
    "RM_ANDROID_GUEST_ADDRESS",
    "RM_ANDROID_GATEWAY",
    "RM_ANDROID_GPU_MODE",
    "RM_ANDROID_CPU_RENDER_LANES",
    "RM_ANDROID_WIDTH",
    "RM_ANDROID_HEIGHT",
    "RM_ANDROID_DPI",
];

/// Defaults for the expert loose-file GUI path. They are compiled from the
/// same target configuration that builds this installer and its payload,
/// rather than being a second hand-maintained copy in Rust.
pub fn default_device_env() -> BTreeMap<String, String> {
    let target = include_str!("../../config/default-device.env");
    REQUIRED_DEVICE_ENV
        .iter()
        .filter_map(|key| {
            let prefix = format!("{key}=");
            let raw = target.lines().find_map(|line| line.strip_prefix(&prefix))?;
            let value = raw
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
                .unwrap_or(raw);
            Some(((*key).to_string(), value.to_string()))
        })
        .collect()
}

pub fn default_enabled_units() -> Vec<String> {
    [
        "rm-android-displayd.service",
        "rm-androidd.service",
        "rm-inkd.service",
        "rm-android-container.service",
        "rm-android-boot-success.service",
        "rm-android-powerd.service",
        "rm-android-sessiond.service",
        "rm-android-sleepd.service",
        "rm-android-usb-ffs.service",
        "rm-android-usbd.service",
        "rm-android-wifi-handoff.service",
    ]
    .iter()
    .map(|unit| (*unit).to_string())
    .collect()
}

pub fn default_required_paths() -> Vec<String> {
    [
        "boot/fitImage",
        "usr/bin/runc",
        "usr/sbin/rm-slotctl",
        "usr/sbin/rm-android-displayd",
        "usr/sbin/rm-session-splash",
        "usr/sbin/rm-android-sleepd",
        "usr/sbin/rm-android-sleepctl",
        "usr/sbin/rm-android-usbd",
        "usr/lib/libquill.so",
        "usr/lib/libjpeg.so.62",
        "usr/share/remarkable-android/session-switching.jpg",
        "usr/lib/remarkable-android/ack-android-boot",
    ]
    .iter()
    .map(|path| (*path).to_string())
    .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Malformed(String),
    UnsupportedSchema(u32),
    Authentication(String),
    Distribution(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::Malformed(detail) => {
                write!(formatter, "release index is malformed: {detail}")
            }
            ManifestError::UnsupportedSchema(found) => write!(
                formatter,
                "release index uses schema {found}; this installer understands {SUPPORTED_SCHEMA}. Update the installer."
            ),
            ManifestError::Authentication(detail) => {
                write!(formatter, "release index authentication failed: {detail}")
            }
            ManifestError::Distribution(detail) => {
                write!(formatter, "release distribution policy refused the catalog: {detail}")
            }
        }
    }
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text.bytes().any(|byte| byte != b'0')
        && text
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase())
}

fn ipv4_cidr(value: &str) -> Option<(u32, u8)> {
    let (address, prefix) = value.split_once('/')?;
    let address = u32::from(address.parse::<Ipv4Addr>().ok()?);
    let prefix = prefix.parse::<u8>().ok()?;
    (1..=32).contains(&prefix).then_some((address, prefix))
}

/// Where an index came from. A published one is held to stricter rules: it
/// arrives over the network, so it must not be able to name a path on this
/// computer, and every artifact has to be fetched over TLS. A local one has
/// already passed through a file picker, so those two rules are replaced by
/// the requirement that each artifact really does name a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Published,
    Local,
}

fn validate(index: &ReleaseIndex, origin: Origin) -> Result<(), ManifestError> {
    if index.releases.is_empty() {
        return Err(ManifestError::Malformed("the release list is empty".into()));
    }
    let mut ids = BTreeSet::new();
    for release in &index.releases {
        if !matches!(release.device.as_str(), "ferrari" | "chiappa") {
            return Err(ManifestError::Malformed(format!(
                "{} names an unsupported device family",
                release.id
            )));
        }
        if release.id.is_empty()
            || !release
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            || !ids.insert(release.id.as_str())
        {
            return Err(ManifestError::Malformed(format!(
                "release id '{}' is unsafe or duplicated",
                release.id
            )));
        }
        if release.requires_base_os.trim().is_empty()
            || release.requires_kernel_release.trim().is_empty()
            || !is_sha256(&release.requires_quill_sha256)
        {
            return Err(ManifestError::Malformed(format!(
                "{} does not pin the complete stock OS/kernel/Quill ABI",
                release.id
            )));
        }
        let channel_ok = !release.runtime_channel.is_empty()
            && release
                .runtime_channel
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !channel_ok {
            return Err(ManifestError::Malformed(format!(
                "{} has an unsafe runtime channel",
                release.id
            )));
        }
        if release.enabled_units.is_empty() || release.required_paths.is_empty() {
            return Err(ManifestError::Malformed(format!(
                "{} does not state the units and paths its payload installs",
                release.id
            )));
        }
        // These are interpolated into a remote shell command as unquoted
        // word-split lists, so anything outside a bare relative path is a
        // command-injection vector.
        for entry in release.enabled_units.iter().chain(&release.required_paths) {
            let safe = !entry.is_empty()
                && !entry.starts_with('/')
                && !entry.contains("..")
                && entry.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/' | '@' | '+')
                });
            if !safe {
                return Err(ManifestError::Malformed(format!(
                    "{} names an unsafe unit or path: {entry}",
                    release.id
                )));
            }
        }
        // Extra masks become symlinks named after them and are word-split in
        // the same remote shell, so they must be plain stock unit names. A
        // release can never use this list to disable part of its own payload.
        let mut seen_masks = std::collections::BTreeSet::new();
        for mask in &release.android_slot_masks {
            let stem_ok = mask.rsplit_once('.').is_some_and(|(stem, kind)| {
                !stem.is_empty()
                    && stem
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '@' | '.'))
                    && !stem.starts_with('.')
                    && !stem.contains("..")
                    && matches!(kind, "service" | "socket" | "timer" | "path")
            });
            let own_unit = mask.starts_with("rm-android")
                || mask.starts_with("rm-inkd")
                || release.enabled_units.contains(mask);
            if !stem_ok
                || own_unit
                || mask.len() > 96
                || !seen_masks.insert(mask.as_str())
                || release.android_slot_masks.len() > 16
            {
                return Err(ManifestError::Malformed(format!(
                    "{} names an unsafe or duplicate Android-slot mask: {mask}",
                    release.id
                )));
            }
        }
        for (key, value) in &release.device_env {
            let key_ok = key.starts_with("RM_")
                && key
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            // These land in a file sourced by root shell scripts on the
            // tablet. The runtime shell-quotes them as a second boundary; the
            // manifest still rejects shell syntax and non-project variables.
            let value_ok = value.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, ' ' | '.' | '_' | '-' | '/' | '+' | ':' | ',' | '@')
            });
            if !key_ok || !value_ok {
                return Err(ManifestError::Malformed(format!(
                    "{}.device_env has an unsafe key or value",
                    release.id
                )));
            }
        }
        for key in REQUIRED_DEVICE_ENV {
            if !release.device_env.contains_key(key) {
                return Err(ManifestError::Malformed(format!(
                    "{} is missing boot-critical device environment key {key}",
                    release.id
                )));
            }
        }
        // These values are sourced by root scripts before runc starts. A
        // syntactically safe but semantically stale value used to pass every
        // release gate and then crash-loop the container. Keep the manifest's
        // boot contract equal to the runtime-prepare contract.
        if release.device_env.get("RM_ANDROID_RUNTIME_CHANNEL") != Some(&release.runtime_channel) {
            return Err(ManifestError::Malformed(format!(
                "{} states two different runtime channels",
                release.id
            )));
        }
        if release.device_env.get("RM_DEVICE_FAMILY") != Some(&release.device) {
            return Err(ManifestError::Malformed(format!(
                "{} states two different device families",
                release.id
            )));
        }
        for key in [
            "RM_ANDROID_CPU_RENDER_LANES",
            "RM_ANDROID_WIDTH",
            "RM_ANDROID_HEIGHT",
            "RM_ANDROID_DPI",
        ] {
            if release
                .device_env
                .get(key)
                .and_then(|value| value.parse::<u32>().ok())
                .is_none_or(|value| value == 0)
            {
                return Err(ManifestError::Malformed(format!(
                    "{} has invalid {key}",
                    release.id
                )));
            }
        }
        if release
            .device_env
            .get("RM_ANDROID_CPU_RENDER_LANES")
            .and_then(|value| value.parse::<u32>().ok())
            .is_none_or(|value| !(1..=4).contains(&value))
        {
            return Err(ManifestError::Malformed(format!(
                "{} has an unsupported CPU render-lane count",
                release.id
            )));
        }
        let declared_data = release
            .device_env
            .get("RM_ANDROID_DATA_BYTES")
            .and_then(|value| value.parse::<u64>().ok());
        if declared_data != Some(release.data_bytes) {
            return Err(ManifestError::Malformed(format!(
                "{} states two different Android userdata sizes",
                release.id
            )));
        }
        if !matches!(
            release
                .device_env
                .get("RM_ANDROID_GPU_MODE")
                .map(String::as_str),
            Some("auto" | "hardware" | "software")
        ) {
            return Err(ManifestError::Malformed(format!(
                "{} names a GPU mode the host runtime refuses",
                release.id
            )));
        }
        let version_ok = release
            .device_env
            .get("RM_ANDROID_VERSION")
            .is_some_and(|value| !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()));
        let sdk_ok = release
            .device_env
            .get("RM_ANDROID_SDK")
            .and_then(|value| value.parse::<u32>().ok())
            .is_some_and(|value| value > 0);
        let kernel_ok = release
            .device_env
            .get("RM_ANDROID_KERNEL_RELEASE")
            .is_some_and(|value| {
                !value.is_empty()
                    && value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
            });
        if !version_ok || !sdk_ok || !kernel_ok {
            return Err(ManifestError::Malformed(format!(
                "{} has invalid Android version, SDK, or kernel release metadata",
                release.id
            )));
        }
        let network = release
            .device_env
            .get("RM_ANDROID_NETWORK")
            .and_then(|value| ipv4_cidr(value));
        let host = release
            .device_env
            .get("RM_ANDROID_HOST_ADDRESS")
            .and_then(|value| ipv4_cidr(value));
        let guest = release
            .device_env
            .get("RM_ANDROID_GUEST_ADDRESS")
            .and_then(|value| ipv4_cidr(value));
        let gateway = release
            .device_env
            .get("RM_ANDROID_GATEWAY")
            .and_then(|value| value.parse::<Ipv4Addr>().ok())
            .map(u32::from);
        let network_ok = match (network, host, guest, gateway) {
            (
                Some((network, prefix)),
                Some((host, host_prefix)),
                Some((guest, guest_prefix)),
                Some(gateway),
            ) => {
                let mask = u32::MAX << (32 - prefix);
                prefix == host_prefix
                    && prefix == guest_prefix
                    && network & mask == network
                    && host & mask == network
                    && guest & mask == network
                    && gateway & mask == network
                    && host != guest
            }
            _ => false,
        };
        if !network_ok {
            return Err(ManifestError::Malformed(format!(
                "{} has inconsistent Android host/guest network metadata",
                release.id
            )));
        }
        if !(1024 * 1024 * 1024..=MAX_DATA_BYTES).contains(&release.data_bytes) {
            return Err(ManifestError::Malformed(format!(
                "{} declares an implausible Android userdata size",
                release.id
            )));
        }
        match origin {
            Origin::Published if release.corresponding_source.is_none() => {
                return Err(ManifestError::Malformed(format!(
                    "{} does not offer corresponding source",
                    release.id
                )));
            }
            Origin::Local if release.corresponding_source.is_some() => {
                return Err(ManifestError::Malformed(format!(
                    "{} is a loose local release but names a remote source archive",
                    release.id
                )));
            }
            _ => {}
        }
        let mut artifacts = vec![
            ("host_payload", &release.host_payload),
            ("boot_writers", &release.boot_writers),
            ("runtime_rootfs", &release.runtime_rootfs),
            ("runtime_overlay", &release.runtime_overlay),
            ("slotctl", &release.slotctl),
        ];
        if let Some(source) = &release.corresponding_source {
            artifacts.push(("corresponding_source", source));
        }
        let mut artifact_basenames = BTreeSet::new();
        for (label, artifact) in artifacts {
            if !is_sha256(&artifact.sha256) {
                return Err(ManifestError::Malformed(format!(
                    "{}.{label} has no lowercase hex sha256",
                    release.id
                )));
            }
            if artifact.size_bytes == 0 || artifact.size_bytes > MAX_ARTIFACT_BYTES {
                return Err(ManifestError::Malformed(format!(
                    "{}.{label} has no valid bounded size",
                    release.id
                )));
            }
            match origin {
                Origin::Published => {
                    if artifact.local_path.is_some() {
                        return Err(ManifestError::Malformed(format!(
                            "{}.{label} names a file on this computer; a published index may not",
                            release.id
                        )));
                    }
                    // An artifact must be fetched over TLS and have one plain,
                    // portable basename. Besides avoiding path tricks, unique
                    // basenames prevent two artifacts from aliasing the same
                    // cache file and changing one another after verification.
                    let parsed = url::Url::parse(&artifact.url).map_err(|error| {
                        ManifestError::Malformed(format!(
                            "{}.{label} has an invalid URL: {error}",
                            release.id
                        ))
                    })?;
                    let basename = parsed.path_segments().and_then(Iterator::last);
                    let basename_ok = basename.is_some_and(|name| {
                        !name.is_empty()
                            && name != "."
                            && name != ".."
                            && name
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                    });
                    if parsed.scheme() != "https"
                        || parsed.host_str().is_none()
                        || !parsed.username().is_empty()
                        || parsed.password().is_some()
                        || parsed.query().is_some()
                        || parsed.fragment().is_some()
                        || !basename_ok
                    {
                        return Err(ManifestError::Malformed(format!(
                            "{}.{label} is not a plain https artifact URL with a safe basename",
                            release.id
                        )));
                    }
                    let basename = basename.ok_or_else(|| {
                        ManifestError::Malformed(format!(
                            "{}.{label} has no artifact basename",
                            release.id
                        ))
                    })?;
                    if !artifact_basenames.insert(basename.to_string()) {
                        return Err(ManifestError::Malformed(format!(
                            "{} uses the same cache basename for more than one artifact",
                            release.id
                        )));
                    }
                }
                Origin::Local => {
                    if artifact.local_path.is_none() {
                        return Err(ManifestError::Malformed(format!(
                            "{}.{label} has no file",
                            release.id
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

impl ReleaseIndex {
    /// Select the namespace compiled into this installer. All five installation
    /// artifacts must share one directory. In test mode an explicit signed test
    /// entry is preserved; an ordinary signed entry is retargeted to the
    /// deterministic `-test` sibling while retaining its authenticated hashes
    /// and sizes. Invalid or mixed-directory entries are never repaired.
    pub fn for_distribution(
        mut self,
        mode: DistributionMode,
    ) -> Result<ReleaseIndex, ManifestError> {
        self.releases = self
            .releases
            .into_iter()
            .filter_map(|release| match (mode, release.distribution_mode()) {
                (DistributionMode::Production, Some(DistributionMode::Production))
                | (DistributionMode::Test, Some(DistributionMode::Test)) => Some(release),
                (DistributionMode::Test, Some(DistributionMode::Production)) => {
                    release.into_test_sibling()
                }
                _ => None,
            })
            .collect();
        if self.releases.is_empty() {
            let requirement = match mode {
                DistributionMode::Production => {
                    "no production release has all installation artifacts in one ordinary release directory"
                }
                DistributionMode::Test => {
                    "no release has a complete artifact directory that can be mapped to a sibling ending in '-test'"
                }
            };
            return Err(ManifestError::Distribution(requirement.into()));
        }
        Ok(self)
    }

    /// Match the Android host observed on the inactive slot. Unlike a fresh
    /// install, this intentionally does not use the currently running stock
    /// version: stock may have been updated after Android was installed.
    /// The boot plan still verifies every host/runtime digest from the chosen
    /// signed release before it changes the selector.
    pub fn installed_android(&self, facts: &DeviceFacts) -> Option<&Release> {
        if !facts.inactive_android_present {
            return None;
        }
        self.releases.iter().find(|release| {
            facts.device_family() == Some(release.device.as_str())
                && (facts.inactive_android_device_family.is_empty()
                    || facts.inactive_android_device_family == release.device)
                && release.id == facts.inactive_android_release_id
                && release.requires_base_os == facts.inactive_android_os_version
                && release.requires_quill_sha256 == facts.inactive_android_quill_sha256
                && release.runtime_channel == facts.inactive_android_runtime_channel
        })
    }

    pub fn parse(text: &str) -> Result<ReleaseIndex, ManifestError> {
        let index: ReleaseIndex = serde_json::from_str(text)
            .map_err(|error| ManifestError::Malformed(error.to_string()))?;
        if index.schema != SUPPORTED_SCHEMA {
            return Err(ManifestError::UnsupportedSchema(index.schema));
        }
        validate(&index, Origin::Published)?;
        Ok(index)
    }

    /// Parse an explicit local developer manifest. Unlike a downloaded
    /// manifest, every artifact must carry a local path; public callers still
    /// go through `parse` or the signed-envelope verifier and cannot name host
    /// files.
    pub fn parse_local(text: &str) -> Result<ReleaseIndex, ManifestError> {
        let index: ReleaseIndex = serde_json::from_str(text)
            .map_err(|error| ManifestError::Malformed(error.to_string()))?;
        if index.schema != SUPPORTED_SCHEMA {
            return Err(ManifestError::UnsupportedSchema(index.schema));
        }
        validate(&index, Origin::Local)?;
        Ok(index)
    }

    /// An index assembled from files the user picked on this computer, for
    /// installing an image that has not been published yet.
    ///
    /// The digests are still the ones every later step checks against - the
    /// caller computes them by reading the files, and the read-back after the
    /// write is compared to them exactly as it is for a published image.
    /// The artifact digests remain verified, but nothing in a loose file says
    /// which stock base it was built from. The caller supplies the complete
    /// currently observed OS/kernel/Quill ABI and the UI has to say so.
    pub fn from_local(releases: Vec<Release>) -> Result<ReleaseIndex, ManifestError> {
        let index = ReleaseIndex {
            schema: SUPPORTED_SCHEMA,
            releases,
        };
        validate(&index, Origin::Local)?;
        Ok(index)
    }

    /// Releases that apply to this device family, newest first as published.
    pub fn for_device<'a>(&'a self, facts: &DeviceFacts) -> Vec<&'a Release> {
        let family = facts.device_family().unwrap_or("");
        self.releases
            .iter()
            .filter(|release| release.device == family)
            .collect()
    }

    /// The release installable on this device right now: one whose base matches
    /// the stock the device is actually running.
    pub fn installable<'a>(&'a self, facts: &DeviceFacts) -> Option<&'a Release> {
        self.for_device(facts).into_iter().find(|release| {
            release.requires_base_os == facts.os_version
                && release.requires_kernel_release == facts.kernel_release
                && release.requires_quill_sha256 == facts.quill_library_sha256
        })
    }
}

/// Authenticate a published release envelope against the keys compiled into
/// the installer, then apply all ordinary schema and artifact validation to
/// its payload. Unknown and revoked keys fail closed.
pub fn verify_signed_release_index(
    envelope_text: &str,
    trusted_keys_text: &str,
    policy: CatalogTrustPolicy,
) -> Result<VerifiedReleaseIndex, ManifestError> {
    let envelope: SignedReleaseIndex = serde_json::from_str(envelope_text)
        .map_err(|error| ManifestError::Authentication(format!("malformed envelope: {error}")))?;
    if envelope.signature_schema != SIGNATURE_SCHEMA {
        return Err(ManifestError::Authentication(format!(
            "unsupported signature schema {}",
            envelope.signature_schema
        )));
    }
    if envelope.sequence == 0 {
        return Err(ManifestError::Authentication(
            "catalog sequence is zero".into(),
        ));
    }
    if envelope.sequence < policy.minimum_sequence {
        return Err(ManifestError::Authentication(format!(
            "catalog sequence {} is older than trusted sequence {}",
            envelope.sequence, policy.minimum_sequence
        )));
    }
    if envelope.issued_unix >= envelope.expires_unix {
        return Err(ManifestError::Authentication(
            "catalog validity interval is empty or reversed".into(),
        ));
    }
    if envelope.issued_unix > policy.now_unix.saturating_add(CATALOG_CLOCK_SKEW_SECONDS) {
        return Err(ManifestError::Authentication(
            "catalog is dated too far in the future; check the computer clock".into(),
        ));
    }
    if envelope.expires_unix <= policy.now_unix {
        return Err(ManifestError::Authentication("catalog has expired".into()));
    }
    let trusted: TrustedReleaseKeys = serde_json::from_str(trusted_keys_text).map_err(|error| {
        ManifestError::Authentication(format!("invalid trusted-key set: {error}"))
    })?;
    validate_trusted_release_keys(&trusted)?;
    let engine = base64::engine::general_purpose::STANDARD;
    let payload = engine
        .decode(&envelope.payload_base64)
        .map_err(|_| ManifestError::Authentication("payload is not valid base64".into()))?;
    let signing_message = envelope.signing_message(&payload);
    if envelope.signatures.len() < trusted.threshold as usize
        || envelope.signatures.len() > trusted.keys.len()
    {
        return Err(ManifestError::Authentication(format!(
            "catalog carries {} signatures, but policy requires {} distinct active signatures",
            envelope.signatures.len(),
            trusted.threshold
        )));
    }
    let active: BTreeMap<_, _> = trusted
        .keys
        .iter()
        .map(|key| (key.id.as_str(), key))
        .collect();
    let revoked: BTreeSet<_> = trusted.revoked.iter().map(String::as_str).collect();
    let mut verified_ids = BTreeSet::new();
    for signature in &envelope.signatures {
        if !verified_ids.insert(signature.key_id.clone()) {
            return Err(ManifestError::Authentication(format!(
                "catalog repeats signing key '{}'",
                signature.key_id
            )));
        }
        if revoked.contains(signature.key_id.as_str()) {
            return Err(ManifestError::Authentication(format!(
                "signing key '{}' is revoked",
                signature.key_id
            )));
        }
        let key = active.get(signature.key_id.as_str()).ok_or_else(|| {
            ManifestError::Authentication(format!("signing key '{}' is unknown", signature.key_id))
        })?;
        let public_bytes = engine
            .decode(&key.public_key_base64)
            .map_err(|_| ManifestError::Authentication("public key is not valid base64".into()))?;
        let public_bytes: [u8; 32] = public_bytes
            .try_into()
            .map_err(|_| ManifestError::Authentication("public key is not 32 bytes".into()))?;
        let verifying_key = VerifyingKey::from_bytes(&public_bytes)
            .map_err(|_| ManifestError::Authentication("public key is not valid Ed25519".into()))?;
        let signature_bytes = engine
            .decode(&signature.signature_base64)
            .map_err(|_| ManifestError::Authentication("signature is not valid base64".into()))?;
        let signature_bytes: [u8; 64] = signature_bytes
            .try_into()
            .map_err(|_| ManifestError::Authentication("signature is not 64 bytes".into()))?;
        verifying_key
            .verify_strict(&signing_message, &Signature::from_bytes(&signature_bytes))
            .map_err(|_| {
                ManifestError::Authentication(format!(
                    "signature from '{}' does not match the payload",
                    signature.key_id
                ))
            })?;
    }
    if verified_ids.len() < trusted.threshold as usize {
        return Err(ManifestError::Authentication(
            "catalog signature threshold was not met".into(),
        ));
    }
    let payload = String::from_utf8(payload)
        .map_err(|_| ManifestError::Authentication("signed payload is not UTF-8".into()))?;
    let index = ReleaseIndex::parse(&payload)?;
    Ok(VerifiedReleaseIndex {
        index,
        key_ids: verified_ids.into_iter().collect(),
        sequence: envelope.sequence,
        issued_unix: envelope.issued_unix,
        expires_unix: envelope.expires_unix,
    })
}

/// What the app should do about the device's stock version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BaseMatch {
    /// A release matches the running stock exactly.
    Ready { release_id: String },
    /// No release matches, but one exists for a newer stock. The user should
    /// take the update path and come back.
    UpdateStockFirst {
        device_os: String,
        needed_os: String,
        release_id: String,
    },
    /// Releases exist for the family, but none is a known newer stock base.
    /// A vendor update cannot be recommended for a downgrade or unknown format.
    UnsupportedStock {
        device_os: String,
        available_os: Vec<String>,
    },
    /// IMG_VERSION matches, but the actual kernel or vendor display library
    /// does not match the release's pinned ABI. Updating cannot be suggested
    /// blindly because it may simply reinstall the same incompatible build.
    IncompatibleAbi {
        device_os: String,
        release_id: String,
    },
    /// Nothing published matches this device at all.
    NoRelease { device_os: String },
}

/// Decide the base story without any I/O, so it can be tested exhaustively.
///
/// Note the deliberate asymmetry: we never suggest *downgrading* stock. A stock
/// downgrade is not something the vendor updater offers, and xochitl migrates
/// its document store forward on first run, so an older stock may not read the
/// user's notebooks back.
pub fn classify_base(index: &ReleaseIndex, facts: &DeviceFacts) -> BaseMatch {
    if let Some(release) = index.installable(facts) {
        return BaseMatch::Ready {
            release_id: release.id.clone(),
        };
    }
    let candidates = index.for_device(facts);
    if let Some(release) = candidates
        .iter()
        .find(|release| release.requires_base_os == facts.os_version)
    {
        return BaseMatch::IncompatibleAbi {
            device_os: facts.os_version.clone(),
            release_id: release.id.clone(),
        };
    }
    // Several stock bases can be published side by side. The vendor updater
    // only ever offers its current release, so the base a tablet can actually
    // reach by updating is the newest one, whatever order the catalog lists
    // them in; an older published base is only useful to tablets already on it.
    let current = stock_version(&facts.os_version);
    let newer = candidates
        .iter()
        .filter_map(|release| {
            let required = stock_version(&release.requires_base_os)?;
            (current.is_some_and(|current| required > current)).then_some((required, *release))
        })
        .max_by_key(|(required, _)| *required)
        .map(|(_, release)| release);
    if let Some(release) = newer {
        return BaseMatch::UpdateStockFirst {
            device_os: facts.os_version.clone(),
            needed_os: release.requires_base_os.clone(),
            release_id: release.id.clone(),
        };
    }
    if !candidates.is_empty() {
        let mut available_os: Vec<_> = candidates
            .iter()
            .map(|release| release.requires_base_os.clone())
            .collect();
        available_os.sort();
        available_os.dedup();
        return BaseMatch::UnsupportedStock {
            device_os: facts.os_version.clone(),
            available_os,
        };
    }
    BaseMatch::NoRelease {
        device_os: facts.os_version.clone(),
    }
}

// IMG_VERSION has four decimal components. Do not guess an ordering for a
// development label, missing component, overflow, or a future format.
fn stock_version(value: &str) -> Option<[u32; 4]> {
    let mut components = value.split('.');
    let mut version = [0; 4];
    for number in &mut version {
        let component = components.next()?;
        if component.is_empty() || !component.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = component.parse().ok()?;
    }
    components.next().is_none().then_some(version)
}
