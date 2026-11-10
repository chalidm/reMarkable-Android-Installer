// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Build offline boot metadata from local, authenticated release material only.
//! Usage: cargo run -p rm-android-installer-runtime --example build_boot_profiles --
//! KEYS OUTPUT [SIGNED_CATALOG LOCAL_STORAGE_ROOT]...
use anyhow::{anyhow, bail, Result};
use rm_android_installer_core as core;
use rm_android_installer_runtime::{executor::payload_manifest, sha256_bytes, sha256_file};
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() < 4 || args.len() % 2 != 0 {
        bail!("expected KEYS OUTPUT [SIGNED_CATALOG LOCAL_STORAGE_ROOT]...");
    }
    let keys = std::fs::read_to_string(&args[0])?;
    let mut profiles = core::BootProfiles {
        schema: 1,
        profiles: Vec::new(),
    };
    for pair in args[2..].chunks_exact(2) {
        let catalog = std::fs::read_to_string(&pair[0])?;
        let envelope: core::SignedReleaseIndex = serde_json::from_str(&catalog)?;
        // Historical catalogs authenticate installed bytes, not permission to
        // install today. Current installer signers approve this immutable set.
        // Fresh-install catalog expiry/rollback/live-publication checks remain.
        let verified = core::verify_signed_release_index(
            &catalog,
            &keys,
            core::CatalogTrustPolicy {
                minimum_sequence: 1,
                now_unix: envelope.issued_unix,
            },
        )
        .map_err(|error| anyhow!(error))?;
        for mut release in verified.index.releases {
            let parts: Vec<_> = release.host_payload.url.rsplit('/').take(2).collect();
            if parts.len() != 2
                || parts
                    .iter()
                    .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('\\'))
            {
                bail!("unsafe local payload path");
            }
            let path = PathBuf::from(&pair[1]).join(parts[1]).join(parts[0]);
            if std::fs::metadata(&path)?.len() != release.host_payload.size_bytes
                || sha256_file(&path).await? != release.host_payload.sha256
            {
                bail!(
                    "local payload does not match the authenticated catalog: {}",
                    path.display()
                );
            }
            let manifest = payload_manifest(&path).await?;
            // A boot profile has no network role. Strip deployment endpoints;
            // placeholders retain the common Release schema for validation.
            for artifact in [
                &mut release.host_payload,
                &mut release.boot_writers,
                &mut release.runtime_rootfs,
                &mut release.runtime_overlay,
                &mut release.slotctl,
                release
                    .corresponding_source
                    .as_mut()
                    .ok_or_else(|| anyhow!("missing source offer"))?,
            ] {
                let name = artifact
                    .url
                    .rsplit('/')
                    .next()
                    .ok_or_else(|| anyhow!("missing artifact basename"))?;
                artifact.url = format!("https://downloads.example.invalid/offline-boot/{name}");
            }
            profiles.profiles.push(core::BootProfile {
                release,
                payload_manifest: manifest.digests,
                payload_permissions: manifest.permissions,
                source_catalog_sha256: sha256_bytes(catalog.as_bytes()),
            });
        }
    }
    profiles
        .profiles
        .sort_by(|a, b| a.release.id.cmp(&b.release.id));
    let document = serde_json::to_string_pretty(&profiles)? + "\n";
    core::BootProfiles::parse(&document).map_err(|error| anyhow!(error))?;
    std::fs::write(&args[1], document)?;
    println!(
        "Wrote {} offline boot profiles from verified local payloads",
        profiles.profiles.len()
    );
    Ok(())
}
