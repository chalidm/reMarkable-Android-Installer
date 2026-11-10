// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Bounded HTTPS reads for small control-plane documents.

use anyhow::{bail, Context, Result};
use rm_android_installer_core::Artifact;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_TEST_PROBE_BYTES: u64 = 4 * 1024 * 1024;

fn validated_https_url(url: &str) -> Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(url).context("control-document URL is malformed")?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        bail!("control documents may only be fetched over https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("control-document URLs may not contain credentials");
    }
    if parsed.fragment().is_some() {
        bail!("control-document URLs may not contain a fragment");
    }
    Ok(parsed)
}

/// Download a UTF-8 control document without allowing a broken or hostile
/// endpoint to consume unbounded memory. Release artifacts use the separate
/// streaming downloader because their expected sizes are manifest-bound.
pub async fn download_https_text(url: &str, maximum_bytes: usize) -> Result<String> {
    let url = validated_https_url(url)?;
    let client = reqwest::Client::builder()
        .user_agent("rm-android-installer")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .with_context(|| format!("cannot reach {url}"))?
        .error_for_status()?;
    if response
        .content_length()
        .is_some_and(|length| length > maximum_bytes as u64)
    {
        bail!("control document exceeds the {maximum_bytes} byte limit");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > maximum_bytes {
            bail!("control document exceeds the {maximum_bytes} byte limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).context("control document is not UTF-8")
}

fn test_probe_url(url: &str, nonce: u128) -> Result<reqwest::Url> {
    let mut parsed = validated_https_url(url)?;
    if parsed.query().is_some() {
        bail!("test release artifact URLs may not contain a query");
    }
    parsed
        .query_pairs_mut()
        .append_pair("rm_test_probe", &nonce.to_string());
    Ok(parsed)
}

/// Prove that one small, signed artifact is still present at the server now.
///
/// Test installers call this even when the full payload is already cached.
/// The cache-busting query and request headers make withdrawing the `-test`
/// directory an effective server-side off switch for new installs, while the
/// signed size and digest prevent the probe from accepting a generic success
/// page or replacement object.
pub async fn verify_live_test_artifact(artifact: &Artifact) -> Result<()> {
    if artifact.size_bytes > MAX_TEST_PROBE_BYTES {
        bail!(
            "the signed test-release availability marker exceeds the {} byte safety limit",
            MAX_TEST_PROBE_BYTES
        );
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is earlier than the Unix epoch")?
        .as_nanos();
    let url = test_probe_url(&artifact.url, nonce)?;
    let client = reqwest::Client::builder()
        .user_agent("rm-android-installer-test-probe")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut response = client
        .get(url)
        .header(
            reqwest::header::CACHE_CONTROL,
            "no-cache, no-store, max-age=0",
        )
        .header(reqwest::header::PRAGMA, "no-cache")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "test release availability check could not reach the server: {}",
                error.without_url()
            )
        })?;
    if !response.status().is_success() {
        bail!(
            "test release availability check returned HTTP {}",
            response.status().as_u16()
        );
    }
    if response
        .content_length()
        .is_some_and(|length| length != artifact.size_bytes)
    {
        bail!("test release availability marker has the wrong size");
    }

    let mut received = 0_u64;
    let mut digest = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        received = received.saturating_add(chunk.len() as u64);
        if received > artifact.size_bytes || received > MAX_TEST_PROBE_BYTES {
            bail!("test release availability marker exceeded its signed size");
        }
        digest.update(&chunk);
    }
    if received != artifact.size_bytes {
        bail!("test release availability marker has the wrong size");
    }
    if hex::encode(digest.finalize()) != artifact.sha256 {
        bail!("test release availability marker failed its signed SHA-256 check");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{test_probe_url, validated_https_url};

    #[test]
    fn control_urls_are_https_hosted_and_never_embed_credentials() {
        assert!(validated_https_url("https://example.test/releases.json?channel=public").is_ok());
        for unsafe_url in [
            "http://example.test/releases.json",
            "https://user:secret@example.test/releases.json",
            "https://example.test/releases.json#other",
            "https://",
        ] {
            assert!(validated_https_url(unsafe_url).is_err(), "{unsafe_url}");
        }
    }

    #[test]
    fn test_probe_is_cache_busted_without_changing_the_signed_path() {
        let url = test_probe_url(
            "https://downloads.example/releases/3.27.3.0-test/boot-writers.sha256",
            42,
        )
        .unwrap();
        assert_eq!(url.path(), "/releases/3.27.3.0-test/boot-writers.sha256");
        assert_eq!(url.query(), Some("rm_test_probe=42"));
        assert!(test_probe_url("https://downloads.example/file?q=1", 42).is_err());
    }
}
