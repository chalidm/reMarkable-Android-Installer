// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand_core::OsRng;
use rm_android_installer_core as core;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const USAGE: &str = "\
usage:
  rm-android-release-tool generate-key --key-id ID --private FILE --keys FILE
  rm-android-release-tool revoke-key --key-id ID --keys FILE
  rm-android-release-tool sign --private FILE --input releases.json --output releases.signed.json --sequence N [--valid-days N]
  rm-android-release-tool cosign --private FILE --input releases.signed.json --output releases.signed.json
  rm-android-release-tool verify --keys FILE --input releases.signed.json [--distribution production|test] [--minimum-sequence N] [--at-unix N]
  rm-android-release-tool sign-artifact --private FILE --artifact FILE --output FILE --source-commit SHA --build-id ID --platform ID
  rm-android-release-tool cosign-artifact --private FILE --artifact FILE --input FILE --output FILE
  rm-android-release-tool verify-artifact --keys FILE --artifact FILE --input FILE";

const ARTIFACT_SIGNATURE_SCHEMA: u32 = 1;
const ARTIFACT_SIGNATURE_CONTEXT: &[u8] = b"rm-android-installer/artifact/v1\0";

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateKeyFile<'a> {
    schema: u32,
    key_id: &'a str,
    secret_key_base64: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BorrowedPrivateKeyFile<'a> {
    schema: u32,
    #[serde(borrow)]
    key_id: &'a str,
    #[serde(borrow)]
    secret_key_base64: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ArtifactIdentity {
    name: String,
    sha256: String,
    size_bytes: u64,
    source_commit: String,
    build_id: String,
    platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedArtifact {
    signature_schema: u32,
    artifact: ArtifactIdentity,
    signatures: Vec<core::ReleaseSignature>,
}

impl SignedArtifact {
    fn signing_message(&self) -> Result<Vec<u8>> {
        let mut message = ARTIFACT_SIGNATURE_CONTEXT.to_vec();
        message.extend(serde_json::to_vec(&self.artifact)?);
        Ok(message)
    }
}

fn value(arguments: &mut impl Iterator<Item = String>, option: &str) -> Result<String> {
    arguments
        .next()
        .ok_or_else(|| anyhow!("{option} needs a value\n\n{USAGE}"))
}

fn options(mut arguments: impl Iterator<Item = String>) -> Result<(String, Vec<(String, String)>)> {
    let action = arguments.next().ok_or_else(|| anyhow!(USAGE))?;
    let mut parsed = Vec::new();
    while let Some(option) = arguments.next() {
        if !option.starts_with("--") {
            bail!("unexpected argument {option}\n\n{USAGE}");
        }
        if parsed.iter().any(|(seen, _)| seen == &option) {
            bail!("option {option} was supplied more than once");
        }
        parsed.push((option.clone(), value(&mut arguments, &option)?));
    }
    Ok((action, parsed))
}

fn allow_only(values: &[(String, String)], allowed: &[&str]) -> Result<()> {
    let allowed: BTreeSet<_> = allowed.iter().copied().collect();
    if let Some((unknown, _)) = values
        .iter()
        .find(|(name, _)| !allowed.contains(name.as_str()))
    {
        bail!("unknown option {unknown}\n\n{USAGE}");
    }
    Ok(())
}

fn required(values: &[(String, String)], name: &str) -> Result<String> {
    values
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| anyhow!("{name} is required\n\n{USAGE}"))
}

fn optional(values: &[(String, String)], name: &str) -> Option<String> {
    values
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn write_private_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("refusing to overwrite private key {}", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    std::fs::rename(source, destination).with_context(|| {
        format!(
            "cannot atomically replace public release file {}",
            destination.display()
        )
    })
}

#[cfg(windows)]
fn atomic_replace(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let destination_display = destination.display().to_string();
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both path buffers are valid, NUL-terminated UTF-16 for the
    // duration of the call. WRITE_THROUGH makes replacement durable.
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| {
            format!("cannot atomically replace public release file {destination_display}")
        });
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("partial");
    if temporary.exists() {
        std::fs::remove_file(&temporary)
            .with_context(|| format!("cannot remove stale release file {}", temporary.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    atomic_replace(&temporary, path)?;
    #[cfg(unix)]
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn load_private(path: &Path) -> Result<(String, SigningKey)> {
    let path_metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("cannot inspect private key {}", path.display()))?;
    if path_metadata.file_type().is_symlink() || !path_metadata.is_file() {
        bail!(
            "private key {} must be a non-symlink regular file",
            path.display()
        );
    }
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("cannot open private key {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened_metadata.dev() != path_metadata.dev()
            || opened_metadata.ino() != path_metadata.ino()
        {
            bail!("private key changed while it was being opened");
        }
        if opened_metadata.uid() != unsafe { libc::geteuid() } {
            bail!("private key {} is not owned by this user", path.display());
        }
        if opened_metadata.mode() & 0o077 != 0 {
            bail!(
                "private key {} is readable by group or other users; run chmod 600 on it",
                path.display()
            );
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if opened_metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("private key {} must not be a reparse point", path.display());
        }
    }
    let mut private_bytes = Zeroizing::new(Vec::new());
    file.read_to_end(&mut private_bytes)
        .with_context(|| format!("cannot read private key {}", path.display()))?;
    let stored: BorrowedPrivateKeyFile = serde_json::from_slice(&private_bytes)?;
    if stored.schema != 1
        || stored.key_id.is_empty()
        || !stored
            .key_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("private key file has an unsupported schema or empty key id");
    }
    let decoded = Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(stored.secret_key_base64)
            .context("private key is not valid base64")?,
    );
    let bytes: Zeroizing<[u8; 32]> = Zeroizing::new(
        decoded
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("private key is not 32 bytes"))?,
    );
    Ok((stored.key_id.to_string(), SigningKey::from_bytes(&bytes)))
}

fn generate_key(key_id: String, private: PathBuf, keys: PathBuf) -> Result<()> {
    if key_id.is_empty()
        || !key_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("key id is empty or unsafe");
    }
    let mut trusted = if keys.exists() {
        serde_json::from_slice::<core::TrustedReleaseKeys>(&std::fs::read(&keys)?)?
    } else {
        core::TrustedReleaseKeys {
            schema: 2,
            threshold: 2,
            keys: Vec::new(),
            revoked: Vec::new(),
        }
    };
    if trusted.keys.iter().any(|key| key.id == key_id)
        || trusted.revoked.iter().any(|id| id == &key_id)
    {
        bail!("key id {key_id} already exists or is revoked");
    }
    if let Some(parent) = private
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let signing = SigningKey::generate(&mut OsRng);
    let engine = base64::engine::general_purpose::STANDARD;
    let encoded_secret = Zeroizing::new(engine.encode(signing.to_bytes()));
    let stored = PrivateKeyFile {
        schema: 1,
        key_id: &key_id,
        secret_key_base64: &encoded_secret,
    };
    let mut private_bytes = Zeroizing::new(serde_json::to_vec_pretty(&stored)?);
    private_bytes.push(b'\n');
    write_private_new(&private, &private_bytes)?;
    trusted.keys.push(core::TrustedReleaseKey {
        id: key_id.clone(),
        public_key_base64: engine.encode(signing.verifying_key().to_bytes()),
    });
    let mut public_bytes = serde_json::to_vec_pretty(&trusted)?;
    public_bytes.push(b'\n');
    write_atomic(&keys, &public_bytes)?;
    println!(
        "Generated {key_id}. Keep {} private and offline.",
        private.display()
    );
    Ok(())
}

fn revoke_key(key_id: String, keys: PathBuf) -> Result<()> {
    let mut trusted: core::TrustedReleaseKeys = serde_json::from_slice(
        &std::fs::read(&keys).with_context(|| format!("cannot read {}", keys.display()))?,
    )?;
    let before = trusted.keys.len();
    trusted.keys.retain(|key| key.id != key_id);
    if trusted.keys.len() == before {
        bail!("active key id {key_id} does not exist");
    }
    if trusted.keys.len() < trusted.threshold as usize {
        bail!(
            "revoking {key_id} would leave fewer active keys than threshold {}; rotate another key first",
            trusted.threshold
        );
    }
    if !trusted.revoked.iter().any(|id| id == &key_id) {
        trusted.revoked.push(key_id.clone());
    }
    let mut bytes = serde_json::to_vec_pretty(&trusted)?;
    bytes.push(b'\n');
    write_atomic(&keys, &bytes)?;
    println!("Revoked {key_id}. Publish a new installer containing this key set.");
    Ok(())
}

fn positive_u64(value: String, name: &str) -> Result<u64> {
    let parsed = value
        .parse::<u64>()
        .with_context(|| format!("{name} must be a positive integer"))?;
    if parsed == 0 {
        bail!("{name} must be greater than zero");
    }
    Ok(parsed)
}

fn sign(
    private: PathBuf,
    input: PathBuf,
    output: PathBuf,
    sequence: u64,
    valid_days: u64,
) -> Result<()> {
    if valid_days > 30 {
        bail!("catalog validity may not exceed 30 days");
    }
    let (key_id, signing) = load_private(&private)?;
    let payload = std::fs::read(&input)
        .with_context(|| format!("cannot read unsigned index {}", input.display()))?;
    let payload_text = std::str::from_utf8(&payload).context("release index is not UTF-8")?;
    core::ReleaseIndex::parse(payload_text)
        .map_err(|error| anyhow!("refusing to sign invalid release index: {error}"))?;
    let issued_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("computer clock is earlier than the Unix epoch")?
        .as_secs();
    let validity_seconds = valid_days
        .checked_mul(24 * 60 * 60)
        .ok_or_else(|| anyhow!("--valid-days is too large"))?;
    let expires_unix = issued_unix
        .checked_add(validity_seconds)
        .ok_or_else(|| anyhow!("catalog expiry overflows the Unix timestamp"))?;
    let engine = base64::engine::general_purpose::STANDARD;
    let mut envelope = core::SignedReleaseIndex {
        signature_schema: core::manifest::SIGNATURE_SCHEMA,
        sequence,
        issued_unix,
        expires_unix,
        payload_base64: engine.encode(&payload),
        signatures: Vec::new(),
    };
    let signature = signing.sign(&envelope.signing_message(&payload));
    envelope.signatures.push(core::ReleaseSignature {
        key_id,
        signature_base64: engine.encode(signature.to_bytes()),
    });
    let mut bytes = serde_json::to_vec_pretty(&envelope)?;
    bytes.push(b'\n');
    write_atomic(&output, &bytes)?;
    println!("Signed {} as {}", input.display(), output.display());
    Ok(())
}

fn cosign(private: PathBuf, input: PathBuf, output: PathBuf) -> Result<()> {
    let (key_id, signing) = load_private(&private)?;
    let mut envelope: core::SignedReleaseIndex = serde_json::from_slice(
        &std::fs::read(&input).with_context(|| format!("cannot read {}", input.display()))?,
    )
    .context("signed release envelope is malformed")?;
    if envelope.signature_schema != core::manifest::SIGNATURE_SCHEMA {
        bail!("refusing to cosign an unsupported signature schema");
    }
    if envelope
        .signatures
        .iter()
        .any(|entry| entry.key_id == key_id)
    {
        bail!("catalog already carries a signature from {key_id}");
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let payload = engine
        .decode(&envelope.payload_base64)
        .context("catalog payload is not valid base64")?;
    let payload_text = std::str::from_utf8(&payload).context("release index is not UTF-8")?;
    core::ReleaseIndex::parse(payload_text)
        .map_err(|error| anyhow!("refusing to cosign invalid release index: {error}"))?;
    let signature = signing.sign(&envelope.signing_message(&payload));
    envelope.signatures.push(core::ReleaseSignature {
        key_id,
        signature_base64: engine.encode(signature.to_bytes()),
    });
    envelope
        .signatures
        .sort_by(|left, right| left.key_id.cmp(&right.key_id));
    let mut bytes = serde_json::to_vec_pretty(&envelope)?;
    bytes.push(b'\n');
    write_atomic(&output, &bytes)?;
    println!("Added an independent signature to {}.", output.display());
    Ok(())
}

/// Real catalogs are always judged against the computer clock. `at_unix` lets a
/// checked-in fixture with a fixed expiry still be verified, as of its own issue
/// time, long after it has expired.
fn catalog_policy(minimum_sequence: u64, at_unix: Option<u64>) -> Result<core::CatalogTrustPolicy> {
    let mut policy = core::CatalogTrustPolicy::current(minimum_sequence)
        .map_err(|error| anyhow!(error.to_string()))?;
    if let Some(at_unix) = at_unix {
        policy.now_unix = at_unix;
    }
    Ok(policy)
}

fn verify(
    keys: PathBuf,
    input: PathBuf,
    distribution: Option<String>,
    minimum_sequence: u64,
    at_unix: Option<u64>,
) -> Result<()> {
    let keys = std::fs::read_to_string(&keys)?;
    let envelope = std::fs::read_to_string(&input)?;
    let policy = catalog_policy(minimum_sequence, at_unix)?;
    let verified = core::verify_signed_release_index(&envelope, &keys, policy)
        .map_err(|error| anyhow!(error.to_string()))?;
    let mut index = verified.index;
    if let Some(distribution) = distribution {
        let mode = core::DistributionMode::parse(&distribution).map_err(|error| anyhow!(error))?;
        index = index
            .for_distribution(mode)
            .map_err(|error| anyhow!(error.to_string()))?;
    }
    println!("Verified {} release(s).", index.releases.len());
    Ok(())
}

fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("cannot open artifact {}", path.display()))?;
    let size = file.metadata()?.len();
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok((format!("{:x}", hasher.finalize()), size))
}

fn validate_artifact_identity(identity: &ArtifactIdentity) -> Result<()> {
    if identity.name.is_empty()
        || Path::new(&identity.name)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(identity.name.as_str())
    {
        bail!("signed artifact name must be one safe basename");
    }
    if identity.sha256.len() != 64
        || !identity.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || identity.size_bytes == 0
    {
        bail!("signed artifact has an invalid digest or size");
    }
    if identity.source_commit.len() != 40
        || !identity
            .source_commit
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        bail!("artifact source commit must be a full Git object id");
    }
    for (label, value) in [
        ("build id", identity.build_id.as_str()),
        ("platform", identity.platform.as_str()),
    ] {
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            bail!("artifact {label} is empty or unsafe");
        }
    }
    Ok(())
}

fn verify_artifact_contents(path: &Path, identity: &ArtifactIdentity) -> Result<()> {
    validate_artifact_identity(identity)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("artifact path has no UTF-8 basename"))?;
    if name != identity.name {
        bail!("artifact basename does not match its signed identity");
    }
    let (digest, size) = sha256_file(path)?;
    if digest != identity.sha256 || size != identity.size_bytes {
        bail!("artifact bytes do not match the signed digest and size");
    }
    Ok(())
}

fn sign_artifact(
    private: PathBuf,
    artifact: PathBuf,
    output: PathBuf,
    source_commit: String,
    build_id: String,
    platform: String,
) -> Result<()> {
    let (key_id, signing) = load_private(&private)?;
    let (sha256, size_bytes) = sha256_file(&artifact)?;
    let name = artifact
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("artifact path has no UTF-8 basename"))?
        .to_string();
    let mut envelope = SignedArtifact {
        signature_schema: ARTIFACT_SIGNATURE_SCHEMA,
        artifact: ArtifactIdentity {
            name,
            sha256,
            size_bytes,
            source_commit,
            build_id,
            platform,
        },
        signatures: Vec::new(),
    };
    validate_artifact_identity(&envelope.artifact)?;
    let signature = signing.sign(&envelope.signing_message()?);
    envelope.signatures.push(core::ReleaseSignature {
        key_id,
        signature_base64: base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
    });
    let mut bytes = serde_json::to_vec_pretty(&envelope)?;
    bytes.push(b'\n');
    write_atomic(&output, &bytes)
}

fn cosign_artifact(
    private: PathBuf,
    artifact: PathBuf,
    input: PathBuf,
    output: PathBuf,
) -> Result<()> {
    let (key_id, signing) = load_private(&private)?;
    let mut envelope: SignedArtifact = serde_json::from_slice(&std::fs::read(&input)?)?;
    if envelope.signature_schema != ARTIFACT_SIGNATURE_SCHEMA {
        bail!("artifact signature schema is unsupported");
    }
    verify_artifact_contents(&artifact, &envelope.artifact)?;
    if envelope
        .signatures
        .iter()
        .any(|signature| signature.key_id == key_id)
    {
        bail!("artifact already carries a signature from {key_id}");
    }
    let signature = signing.sign(&envelope.signing_message()?);
    envelope.signatures.push(core::ReleaseSignature {
        key_id,
        signature_base64: base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()),
    });
    envelope
        .signatures
        .sort_by(|left, right| left.key_id.cmp(&right.key_id));
    let mut bytes = serde_json::to_vec_pretty(&envelope)?;
    bytes.push(b'\n');
    write_atomic(&output, &bytes)
}

fn verify_artifact(keys: PathBuf, artifact: PathBuf, input: PathBuf) -> Result<()> {
    let trusted: core::TrustedReleaseKeys = serde_json::from_slice(&std::fs::read(keys)?)?;
    core::validate_trusted_release_keys(&trusted)
        .map_err(|error| anyhow!("trusted artifact key policy is invalid: {error}"))?;
    let envelope: SignedArtifact = serde_json::from_slice(&std::fs::read(input)?)?;
    if envelope.signature_schema != ARTIFACT_SIGNATURE_SCHEMA {
        bail!("artifact signature schema is unsupported");
    }
    verify_artifact_contents(&artifact, &envelope.artifact)?;
    let message = envelope.signing_message()?;
    let revoked: BTreeSet<_> = trusted.revoked.iter().map(String::as_str).collect();
    let active: std::collections::BTreeMap<_, _> = trusted
        .keys
        .iter()
        .map(|key| (key.id.as_str(), key.public_key_base64.as_str()))
        .collect();
    if active.len() != trusted.keys.len() {
        bail!("trusted artifact key ids are duplicated");
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let mut verified = BTreeSet::new();
    for entry in &envelope.signatures {
        if !verified.insert(entry.key_id.as_str()) {
            bail!("artifact repeats a signer id");
        }
        if revoked.contains(entry.key_id.as_str()) {
            bail!("artifact uses a revoked signer");
        }
        let encoded = active
            .get(entry.key_id.as_str())
            .ok_or_else(|| anyhow!("artifact uses an unknown signer"))?;
        let public: [u8; 32] = engine
            .decode(encoded)?
            .try_into()
            .map_err(|_| anyhow!("artifact public key is not 32 bytes"))?;
        let signature: [u8; 64] = engine
            .decode(&entry.signature_base64)?
            .try_into()
            .map_err(|_| anyhow!("artifact signature is not 64 bytes"))?;
        VerifyingKey::from_bytes(&public)?
            .verify_strict(&message, &Signature::from_bytes(&signature))
            .map_err(|_| anyhow!("artifact signature verification failed"))?;
    }
    if verified.len() < trusted.threshold as usize {
        bail!("artifact does not meet the trusted signature threshold");
    }
    println!(
        "Verified {} ({} independent signatures).",
        artifact.display(),
        verified.len()
    );
    Ok(())
}

fn run() -> Result<()> {
    let (action, values) = options(std::env::args().skip(1))?;
    match action.as_str() {
        "generate-key" => {
            allow_only(&values, &["--key-id", "--private", "--keys"])?;
            generate_key(
                required(&values, "--key-id")?,
                PathBuf::from(required(&values, "--private")?),
                PathBuf::from(required(&values, "--keys")?),
            )
        }
        "revoke-key" => {
            allow_only(&values, &["--key-id", "--keys"])?;
            revoke_key(
                required(&values, "--key-id")?,
                PathBuf::from(required(&values, "--keys")?),
            )
        }
        "sign" => {
            allow_only(
                &values,
                &[
                    "--private",
                    "--input",
                    "--output",
                    "--sequence",
                    "--valid-days",
                ],
            )?;
            sign(
                PathBuf::from(required(&values, "--private")?),
                PathBuf::from(required(&values, "--input")?),
                PathBuf::from(required(&values, "--output")?),
                positive_u64(required(&values, "--sequence")?, "--sequence")?,
                positive_u64(
                    optional(&values, "--valid-days").unwrap_or_else(|| "30".into()),
                    "--valid-days",
                )?,
            )
        }
        "cosign" => {
            allow_only(&values, &["--private", "--input", "--output"])?;
            cosign(
                PathBuf::from(required(&values, "--private")?),
                PathBuf::from(required(&values, "--input")?),
                PathBuf::from(required(&values, "--output")?),
            )
        }
        "verify" => {
            allow_only(
                &values,
                &[
                    "--keys",
                    "--input",
                    "--distribution",
                    "--minimum-sequence",
                    "--at-unix",
                ],
            )?;
            verify(
                PathBuf::from(required(&values, "--keys")?),
                PathBuf::from(required(&values, "--input")?),
                optional(&values, "--distribution"),
                positive_u64(
                    optional(&values, "--minimum-sequence").unwrap_or_else(|| "1".into()),
                    "--minimum-sequence",
                )?,
                optional(&values, "--at-unix")
                    .map(|value| positive_u64(value, "--at-unix"))
                    .transpose()?,
            )
        }
        "sign-artifact" => {
            allow_only(
                &values,
                &[
                    "--private",
                    "--artifact",
                    "--output",
                    "--source-commit",
                    "--build-id",
                    "--platform",
                ],
            )?;
            sign_artifact(
                PathBuf::from(required(&values, "--private")?),
                PathBuf::from(required(&values, "--artifact")?),
                PathBuf::from(required(&values, "--output")?),
                required(&values, "--source-commit")?,
                required(&values, "--build-id")?,
                required(&values, "--platform")?,
            )
        }
        "cosign-artifact" => {
            allow_only(&values, &["--private", "--artifact", "--input", "--output"])?;
            cosign_artifact(
                PathBuf::from(required(&values, "--private")?),
                PathBuf::from(required(&values, "--artifact")?),
                PathBuf::from(required(&values, "--input")?),
                PathBuf::from(required(&values, "--output")?),
            )
        }
        "verify-artifact" => {
            allow_only(&values, &["--keys", "--artifact", "--input"])?;
            verify_artifact(
                PathBuf::from(required(&values, "--keys")?),
                PathBuf::from(required(&values, "--artifact")?),
                PathBuf::from(required(&values, "--input")?),
            )
        }
        _ => bail!(USAGE),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_commands_reject_unknown_and_duplicate_options() {
        assert!(options(
            ["sign", "--input", "one", "--input", "two"]
                .into_iter()
                .map(str::to_string)
        )
        .is_err());
        let (_, values) = options(
            [
                "verify",
                "--keys",
                "keys.json",
                "--input",
                "release.json",
                "--typo",
                "x",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();
        assert!(allow_only(&values, &["--keys", "--input", "--distribution"]).is_err());
    }

    #[test]
    fn artifacts_require_two_independent_valid_signatures() {
        let temp = tempfile::tempdir().unwrap();
        let artifact = temp.path().join("installer.bin");
        std::fs::write(&artifact, b"verified installer bytes").unwrap();
        let engine = base64::engine::general_purpose::STANDARD;
        let mut public = Vec::new();
        let mut private = Vec::new();
        for (index, seed) in [11u8, 12u8].into_iter().enumerate() {
            let id = format!("test-{index}");
            let signing = SigningKey::from_bytes(&[seed; 32]);
            let path = temp.path().join(format!("{id}.json"));
            let encoded_secret = engine.encode(signing.to_bytes());
            let mut bytes = serde_json::to_vec_pretty(&PrivateKeyFile {
                schema: 1,
                key_id: &id,
                secret_key_base64: &encoded_secret,
            })
            .unwrap();
            bytes.push(b'\n');
            write_private_new(&path, &bytes).unwrap();
            private.push(path);
            public.push(core::TrustedReleaseKey {
                id,
                public_key_base64: engine.encode(signing.verifying_key().to_bytes()),
            });
        }
        let keys = temp.path().join("keys.json");
        std::fs::write(
            &keys,
            serde_json::to_vec(&core::TrustedReleaseKeys {
                schema: 2,
                threshold: 2,
                keys: public,
                revoked: Vec::new(),
            })
            .unwrap(),
        )
        .unwrap();
        let envelope = temp.path().join("installer.sig.json");
        sign_artifact(
            private[0].clone(),
            artifact.clone(),
            envelope.clone(),
            "a".repeat(40),
            "test-build".into(),
            "windows-x86_64".into(),
        )
        .unwrap();
        assert!(verify_artifact(keys.clone(), artifact.clone(), envelope.clone()).is_err());
        cosign_artifact(
            private[1].clone(),
            artifact.clone(),
            envelope.clone(),
            envelope.clone(),
        )
        .unwrap();
        verify_artifact(keys.clone(), artifact.clone(), envelope.clone()).unwrap();
        std::fs::write(&artifact, b"tampered installer bytes").unwrap();
        assert!(verify_artifact(keys, artifact, envelope).is_err());
    }

    #[test]
    fn artifact_threshold_rejects_one_key_under_two_ids() {
        let temp = tempfile::tempdir().unwrap();
        let artifact = temp.path().join("installer.bin");
        std::fs::write(&artifact, b"one cryptographic identity").unwrap();
        let engine = base64::engine::general_purpose::STANDARD;
        let signing = SigningKey::from_bytes(&[29u8; 32]);
        let mut private = Vec::new();
        for id in ["operator-one", "operator-two"] {
            let path = temp.path().join(format!("{id}.json"));
            let encoded_secret = engine.encode(signing.to_bytes());
            let mut bytes = serde_json::to_vec_pretty(&PrivateKeyFile {
                schema: 1,
                key_id: id,
                secret_key_base64: &encoded_secret,
            })
            .unwrap();
            bytes.push(b'\n');
            write_private_new(&path, &bytes).unwrap();
            private.push(path);
        }
        let encoded_public = engine.encode(signing.verifying_key().to_bytes());
        let keys = temp.path().join("keys.json");
        std::fs::write(
            &keys,
            serde_json::to_vec(&core::TrustedReleaseKeys {
                schema: 2,
                threshold: 2,
                keys: vec![
                    core::TrustedReleaseKey {
                        id: "operator-one".into(),
                        public_key_base64: encoded_public.clone(),
                    },
                    core::TrustedReleaseKey {
                        id: "operator-two".into(),
                        public_key_base64: encoded_public,
                    },
                ],
                revoked: vec![],
            })
            .unwrap(),
        )
        .unwrap();
        let envelope = temp.path().join("installer.sig.json");
        sign_artifact(
            private[0].clone(),
            artifact.clone(),
            envelope.clone(),
            "b".repeat(40),
            "test-build".into(),
            "windows-x86_64".into(),
        )
        .unwrap();
        cosign_artifact(
            private[1].clone(),
            artifact.clone(),
            envelope.clone(),
            envelope.clone(),
        )
        .unwrap();

        let error = verify_artifact(keys, artifact, envelope).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("duplicate active public key material"),
            "{error:#}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_signing_keys_must_not_be_symlinks() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("private.json");
        let link = temp.path().join("private-link.json");
        let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let mut bytes = serde_json::to_vec(&PrivateKeyFile {
            schema: 1,
            key_id: "test-key",
            secret_key_base64: &secret,
        })
        .unwrap();
        bytes.push(b'\n');
        write_private_new(&target, &bytes).unwrap();
        symlink(&target, &link).unwrap();
        assert!(load_private(&link).is_err());
        assert!(load_private(&target).is_ok());
    }

    #[test]
    fn catalog_verification_time_can_be_pinned_for_fixtures() {
        let temp = tempfile::tempdir().unwrap();
        let engine = base64::engine::general_purpose::STANDARD;
        let mut private = Vec::new();
        let mut public = Vec::new();
        for (index, seed) in [41u8, 42u8].into_iter().enumerate() {
            let id = format!("fixture-{index}");
            let signing = SigningKey::from_bytes(&[seed; 32]);
            let path = temp.path().join(format!("{id}.json"));
            let encoded_secret = engine.encode(signing.to_bytes());
            let mut bytes = serde_json::to_vec_pretty(&PrivateKeyFile {
                schema: 1,
                key_id: &id,
                secret_key_base64: &encoded_secret,
            })
            .unwrap();
            bytes.push(b'\n');
            write_private_new(&path, &bytes).unwrap();
            private.push(path);
            public.push(core::TrustedReleaseKey {
                id,
                public_key_base64: engine.encode(signing.verifying_key().to_bytes()),
            });
        }
        let keys = temp.path().join("keys.json");
        std::fs::write(
            &keys,
            serde_json::to_vec(&core::TrustedReleaseKeys {
                schema: 2,
                threshold: 2,
                keys: public,
                revoked: Vec::new(),
            })
            .unwrap(),
        )
        .unwrap();
        let unsigned = temp.path().join("releases.json");
        std::fs::write(
            &unsigned,
            include_str!("../../manifest/releases.example.json"),
        )
        .unwrap();
        let signed = temp.path().join("releases.signed.json");
        sign(private[0].clone(), unsigned, signed.clone(), 1, 1).unwrap();
        cosign(private[1].clone(), signed.clone(), signed.clone()).unwrap();
        let envelope: core::SignedReleaseIndex =
            serde_json::from_slice(&std::fs::read(&signed).unwrap()).unwrap();

        let check = |at_unix: Option<u64>| verify(keys.clone(), signed.clone(), None, 1, at_unix);
        // Without a pinned time the computer clock decides, as in production.
        check(None).unwrap();
        // A fixture is verified as of its own issue time, however old it is.
        check(Some(envelope.issued_unix)).unwrap();
        // The pinned time is still enforced in both directions.
        assert!(check(Some(envelope.expires_unix)).is_err());
        assert!(check(Some(envelope.expires_unix + 30 * 24 * 60 * 60)).is_err());
        assert!(check(Some(envelope.issued_unix - 30 * 24 * 60 * 60)).is_err());
    }

    #[test]
    fn pinned_verification_time_is_an_ordinary_positive_option() {
        let (_, values) = options(
            ["verify", "--keys", "k", "--input", "i", "--at-unix", "7"]
                .into_iter()
                .map(str::to_string),
        )
        .unwrap();
        assert_eq!(optional(&values, "--at-unix").as_deref(), Some("7"));
        assert!(positive_u64("0".into(), "--at-unix").is_err());
        let policy = catalog_policy(3, Some(7)).unwrap();
        assert_eq!((policy.minimum_sequence, policy.now_unix), (3, 7));
        assert!(catalog_policy(3, None).unwrap().now_unix > 1_700_000_000);
    }
}
