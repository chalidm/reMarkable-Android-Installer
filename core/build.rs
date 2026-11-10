// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

fn required_object<'a>(value: &'a Value, name: &str) -> &'a Map<String, Value> {
    value
        .as_object()
        .unwrap_or_else(|| panic!("installer build sidecar field '{name}' must be an object"))
}

fn required_string<'a>(object: &'a Map<String, Value>, name: &str) -> &'a str {
    object
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            panic!("installer build sidecar field '{name}' must be a non-empty string")
        })
}

fn strict_https(value: &str, name: &str, directory: Option<bool>) {
    let parsed = url::Url::parse(value).unwrap_or_else(|error| {
        panic!("installer build sidecar field '{name}' is invalid: {error}")
    });
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        panic!(
            "installer build sidecar field '{name}' must be a credential-free HTTPS URL without query or fragment"
        );
    }
    if let Some(directory) = directory {
        if directory != parsed.path().ends_with('/') {
            panic!(
                "installer build sidecar field '{name}' {} end in '/'",
                if directory { "must" } else { "must not" }
            );
        }
    }
}

fn read_sidecar(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap_or_else(|error| {
        panic!(
            "cannot read installer build sidecar {}: {error}",
            path.display()
        )
    });
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "installer build sidecar {} is not valid JSON: {error}",
            path.display()
        )
    })
}

fn main() {
    println!("cargo:rerun-if-env-changed=RM_INSTALLER_BUILD_CONFIG");
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is unavailable"),
    );
    let path = std::env::var_os("RM_INSTALLER_BUILD_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("../config/installer-build.example.json"));
    println!("cargo:rerun-if-changed={}", path.display());

    let document = read_sidecar(&path);
    let object = required_object(&document, "root");
    let allowed = [
        "schema",
        "distribution_mode",
        "minimum_catalog_sequence",
        "release_index_url",
        "usage",
        "project_links",
        "trusted_release_keys",
    ];
    if let Some(unexpected) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        panic!("installer build sidecar contains unknown field '{unexpected}'");
    }
    if object.get("schema").and_then(Value::as_u64) != Some(1) {
        panic!("installer build sidecar schema must be 1");
    }
    match required_string(object, "distribution_mode") {
        "production" | "test" => {}
        _ => panic!("installer build sidecar distribution_mode must be 'production' or 'test'"),
    }
    if object
        .get("minimum_catalog_sequence")
        .and_then(Value::as_u64)
        .is_none_or(|sequence| sequence == 0)
    {
        panic!("installer build sidecar minimum_catalog_sequence must be a positive integer");
    }

    strict_https(
        required_string(object, "release_index_url"),
        "release_index_url",
        Some(false),
    );
    let links = required_object(
        object
            .get("project_links")
            .unwrap_or_else(|| panic!("installer build sidecar lacks project_links")),
        "project_links",
    );
    for field in ["github", "website"] {
        strict_https(required_string(links, field), field, None);
    }
    let trusted = required_object(
        object
            .get("trusted_release_keys")
            .unwrap_or_else(|| panic!("installer build sidecar lacks trusted_release_keys")),
        "trusted_release_keys",
    );
    if trusted.get("schema").and_then(Value::as_u64) != Some(2)
        || trusted
            .get("threshold")
            .and_then(Value::as_u64)
            .is_none_or(|threshold| threshold < 2)
        || trusted.get("keys").and_then(Value::as_array).is_none()
        || trusted.get("revoked").and_then(Value::as_array).is_none()
    {
        panic!(
            "trusted_release_keys must contain schema 2, threshold >= 2, keys, and revoked arrays"
        );
    }

    let runtime =
        serde_json::to_string(&document).expect("cannot serialize installer runtime configuration");
    println!("cargo:rustc-env=RM_INSTALLER_RUNTIME_BUILD_CONFIG_JSON={runtime}");
}
