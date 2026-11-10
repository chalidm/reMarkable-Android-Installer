// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Immutable boot verification data, covered by the installer's release signature.
//! Generated from authenticated catalogs and checksum-verified local payloads.
//! Never authorizes a fresh installation or loads a tablet-supplied manifest.

use crate::{DeviceFacts, Release, ReleaseIndex};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootProfile {
    pub release: Release,
    pub payload_manifest: String,
    pub payload_permissions: String,
    pub source_catalog_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootProfiles {
    pub schema: u32,
    pub profiles: Vec<BootProfile>,
}

impl BootProfiles {
    pub fn parse(text: &str) -> Result<Self, String> {
        let profiles: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if profiles.schema != 1 {
            return Err("unsupported offline boot profile schema".into());
        }
        let index = ReleaseIndex {
            schema: crate::manifest::SUPPORTED_SCHEMA,
            releases: profiles
                .profiles
                .iter()
                .map(|p| p.release.clone())
                .collect(),
        };
        ReleaseIndex::parse(&serde_json::to_string(&index).map_err(|e| e.to_string())?)
            .map_err(|error| error.to_string())?;
        for profile in &profiles.profiles {
            let slotctl = format!("{}  usr/sbin/rm-slotctl", profile.release.slotctl.sha256);
            if !profile.payload_manifest.lines().any(|line| line == slotctl)
                || profile.payload_permissions.trim().is_empty()
                || profile.source_catalog_sha256.len() != 64
                || !profile
                    .source_catalog_sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit())
            {
                return Err("incomplete offline boot verification data".into());
            }
        }
        Ok(profiles)
    }

    pub fn installed(&self, facts: &DeviceFacts) -> Result<&BootProfile, String> {
        let profile = self.profiles.iter().find(|profile| {
            profile.release.id == facts.inactive_android_release_id
                && facts.device_family() == Some(profile.release.device.as_str())
        }).ok_or("This installer has no offline verification data for the installed Android release. Use an installer that supports that release; no download or reinstallation was started.")?;
        crate::validate_android_boot(facts, &profile.release)?;
        Ok(profile)
    }
}

pub fn embedded_boot_profiles() -> Result<BootProfiles, String> {
    BootProfiles::parse(include_str!("../../config/boot-profiles.json"))
}
