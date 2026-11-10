// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Validated, sanitized build-time distribution configuration.
//!
//! The public build uses ordinary HTTPS downloads and public verification keys.
//! Builders can select their own feed with RM_INSTALLER_BUILD_CONFIG.

use crate::{validate_trusted_release_keys, DistributionMode, TrustedReleaseKeys};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectLinks {
    pub github: String,
    pub website: String,
}

/// Separate aggregate counter endpoint on the package server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageConfig {
    pub endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerBuildConfig {
    pub schema: u32,
    pub distribution_mode: DistributionMode,
    /// Oldest offline-signed catalog this binary will ever accept. Newer
    /// generations remain usable without recompiling the installer.
    pub minimum_catalog_sequence: u64,
    pub release_index_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageConfig>,
    pub project_links: ProjectLinks,
    pub trusted_release_keys: TrustedReleaseKeys,
}

fn strict_https(value: &str, name: &str, directory: Option<bool>) -> Result<Url, String> {
    let parsed = Url::parse(value).map_err(|error| format!("{name} is malformed: {error}"))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(format!(
            "{name} must be a credential-free HTTPS URL without query or fragment"
        ));
    }
    if let Some(directory) = directory {
        if directory != parsed.path().ends_with('/') {
            return Err(format!(
                "{name} {} end in '/'",
                if directory { "must" } else { "must not" }
            ));
        }
    }
    Ok(parsed)
}

impl InstallerBuildConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(text)
            .map_err(|error| format!("installer build configuration is invalid: {error}"))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema != 1 {
            return Err(format!(
                "unsupported installer build configuration schema {}",
                self.schema
            ));
        }
        if self.minimum_catalog_sequence == 0 {
            return Err("minimum_catalog_sequence must be greater than zero".into());
        }
        strict_https(&self.release_index_url, "release_index_url", Some(false))?;
        if let Some(usage) = &self.usage {
            let endpoint = strict_https(&usage.endpoint, "usage.endpoint", Some(false))?;
            let catalog = strict_https(&self.release_index_url, "release_index_url", Some(false))?;
            if endpoint.origin() != catalog.origin() {
                return Err("usage counts must use the same HTTPS server as downloads".into());
            }
        }
        strict_https(&self.project_links.github, "project_links.github", None)?;
        strict_https(&self.project_links.website, "project_links.website", None)?;
        validate_trusted_release_keys(&self.trusted_release_keys)
            .map_err(|error| format!("trusted_release_keys is invalid: {error}"))?;
        Ok(())
    }

    pub fn trusted_release_keys_json(&self) -> String {
        serde_json::to_string(&self.trusted_release_keys)
            .expect("trusted release keys are always serializable")
    }
}

pub fn installer_build_config() -> &'static InstallerBuildConfig {
    static CONFIG: OnceLock<InstallerBuildConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        InstallerBuildConfig::parse(env!("RM_INSTALLER_RUNTIME_BUILD_CONFIG_JSON"))
            .expect("compiled installer build configuration failed validation")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_in_example_is_valid_and_non_routable() {
        let config =
            InstallerBuildConfig::parse(include_str!("../../config/installer-build.example.json"))
                .unwrap();
        assert_eq!(config.distribution_mode, DistributionMode::Production);
        assert!(config.release_index_url.contains(".invalid/"));
    }

    #[test]
    fn compiled_configuration_is_valid() {
        installer_build_config().validate().unwrap();
    }

    #[test]
    fn download_configuration_requires_credential_free_https() {
        let mut config = installer_build_config().clone();
        for invalid in [
            "http://downloads.example.invalid/releases.json",
            "https://user:password@downloads.example.invalid/releases.json",
            "https://downloads.example.invalid/releases.json?token=example",
        ] {
            config.release_index_url = invalid.into();
            assert!(config.validate().is_err());
        }
        config.release_index_url = "https://static.example.invalid/releases.json".into();
        config.validate().unwrap();
    }
    #[test]
    fn usage_endpoint_is_optional_and_cannot_carry_identifiers_or_use_another_server() {
        let mut config = installer_build_config().clone();
        config.usage = None;
        config.validate().unwrap();
        let origin = Url::parse(&config.release_index_url)
            .unwrap()
            .origin()
            .ascii_serialization();
        config.usage = Some(UsageConfig {
            endpoint: format!("{origin}/gateway/usage/v1/count"),
        });
        config.validate().unwrap();
        for invalid in [
            "http://example.invalid/count",
            "https://other.invalid/count",
            "https://user:secret@example.invalid/count",
            "https://example.invalid/count?uid=unique",
        ] {
            config.usage.as_mut().unwrap().endpoint = invalid.into();
            assert!(config.validate().is_err());
        }
    }
}
