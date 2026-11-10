// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Local, privacy-bounded diagnostics for public installer testing.
//!
//! Logs are JSON Lines so a partially written session remains readable. They
//! never leave the computer automatically, never receive credentials or user
//! documents, and replace common user-specific path prefixes before writing.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_FILES: usize = 20;
const MAX_STRING_BYTES: usize = 16 * 1024;

fn truncate_utf8(text: &mut String, maximum_bytes: usize) {
    if text.len() <= maximum_bytes {
        return;
    }
    let mut boundary = maximum_bytes;
    while !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    text.truncate(boundary);
    text.push_str("<truncated>");
}

#[derive(Clone)]
pub struct DiagnosticLog {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    file: File,
    path: PathBuf,
    component: String,
    session_id: String,
    redactions: Vec<(String, String)>,
}

pub fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn private_directory(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("cannot create diagnostic directory {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("cannot create diagnostic log {}", path.display()))
}

fn redaction_roots() -> Vec<(String, String)> {
    let mut roots = Vec::new();
    for (name, replacement) in [
        ("HOME", "<user-home>"),
        ("USERPROFILE", "<user-home>"),
        ("TEMP", "<temporary-directory>"),
        ("TMP", "<temporary-directory>"),
        ("TMPDIR", "<temporary-directory>"),
    ] {
        if let Ok(value) = std::env::var(name) {
            if value.len() > 2 && !roots.iter().any(|(known, _)| known == &value) {
                roots.push((value, replacement.to_string()));
            }
        }
    }
    roots.sort_by_key(|item| std::cmp::Reverse(item.0.len()));
    roots
}

fn redact_tokens(mut text: String) -> String {
    for prefix in ["install:", "update:", "restore:", "uninstall:"] {
        while let Some(start) = text.find(prefix) {
            let end = text[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ',' | ')'))
                .map(|offset| start + offset)
                .unwrap_or(text.len());
            text.replace_range(start..end, "<confirmation-token>");
        }
    }
    text
}

fn redact_assignment(mut text: String, prefix: &str, replacement: &str) -> String {
    let mut search_from = 0;
    while let Some(relative) = text[search_from..].find(prefix) {
        let start = search_from + relative;
        let value_start = start + prefix.len();
        let end = text[value_start..]
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ',' | ')' | ']' | '}')
            })
            .map(|offset| value_start + offset)
            .unwrap_or(text.len());
        text.replace_range(start..end, replacement);
        search_from = start + replacement.len();
    }
    text
}

fn redact_string(text: &str, roots: &[(String, String)]) -> String {
    let mut safe = text.to_string();
    for (root, replacement) in roots {
        safe = safe.replace(root, replacement);
        // Windows APIs and errors are inconsistent about slash direction.
        safe = safe.replace(&root.replace('\\', "/"), replacement);
    }
    safe = redact_tokens(safe);
    // Inventory normally succeeds and records only a short prefix. If a
    // remote command fails after printing a partial inventory, its error chain
    // can still contain the assignment itself; never let that exceptional path
    // disclose the complete already-hashed eMMC CID.
    safe = redact_assignment(safe, "serial_hash=", "serial_hash=<device-id>");
    truncate_utf8(&mut safe, MAX_STRING_BYTES);
    safe
}

fn redact_value(value: &mut Value, roots: &[(String, String)]) {
    match value {
        Value::String(text) => *text = redact_string(text, roots),
        Value::Array(values) => {
            for value in values {
                redact_value(value, roots);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                redact_value(value, roots);
            }
        }
        _ => {}
    }
}

fn prune_old_logs(directory: &Path, component: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let prefix = format!("{component}-");
    let mut logs: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let owned_name = path
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|name| name.starts_with(&prefix));
            (owned_name && path.extension().and_then(|value| value.to_str()) == Some("jsonl"))
                .then_some((entry.metadata().ok()?.modified().ok()?, path))
        })
        .collect();
    logs.sort_by_key(|(modified, _)| *modified);
    let remove_count = logs.len().saturating_sub(keep);
    for (_, path) in logs.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

impl DiagnosticLog {
    pub fn create(directory: &Path, component: &str) -> Result<Self> {
        private_directory(directory)?;
        let safe_component: String = component
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        if safe_component.is_empty() {
            anyhow::bail!("diagnostic component name contains no safe characters");
        }
        // Make room before create, so the documented retention bound includes
        // the session being opened now rather than allowing N+1 indefinitely.
        // Only files with our own component prefix are eligible: a CLI caller
        // may deliberately choose a directory that also contains unrelated
        // JSONL data.
        prune_old_logs(directory, &safe_component, MAX_LOG_FILES.saturating_sub(1));
        let now = unix_millis();
        let base_session_id = format!("{now}-{}", std::process::id());
        let mut created = None;
        for suffix in 0..10_000u32 {
            let session_id = if suffix == 0 {
                base_session_id.clone()
            } else {
                format!("{base_session_id}-{suffix}")
            };
            let path = directory.join(format!("{safe_component}-{session_id}.jsonl"));
            match private_file(&path) {
                Ok(file) => {
                    created = Some((session_id, path, file));
                    break;
                }
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::AlreadyExists) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        let (session_id, path, file) = created
            .ok_or_else(|| anyhow::anyhow!("cannot allocate a unique diagnostic log file"))?;
        let log = Self {
            inner: Arc::new(Mutex::new(Inner {
                file,
                path,
                component: safe_component,
                session_id,
                redactions: redaction_roots(),
            })),
        };
        log.record(
            "session_started",
            json!({
                "component": component,
                "runtime_version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
            }),
        );
        Ok(log)
    }

    pub fn path(&self) -> PathBuf {
        self.inner
            .lock()
            .map(|inner| inner.path.clone())
            .unwrap_or_default()
    }

    pub fn session_id(&self) -> String {
        self.inner
            .lock()
            .map(|inner| inner.session_id.clone())
            .unwrap_or_default()
    }

    /// Move the live log into a user-selected workspace without breaking any
    /// clones held by the device transport or progress reporter. This is a
    /// copy-and-switch operation rather than a rename because the selected
    /// folder may be on another volume. The original is removed only after the
    /// complete log has been flushed into its new owner-only file.
    pub fn relocate(&self, directory: &Path) -> Result<PathBuf> {
        private_directory(directory)?;
        let directory = std::fs::canonicalize(directory).with_context(|| {
            format!(
                "cannot resolve diagnostic directory {}",
                directory.display()
            )
        })?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("diagnostic log lock is poisoned"))?;

        if inner
            .path
            .parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok())
            .as_ref()
            == Some(&directory)
        {
            return Ok(inner.path.clone());
        }

        prune_old_logs(
            &directory,
            &inner.component,
            MAX_LOG_FILES.saturating_sub(1),
        );
        let filename = inner
            .path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("diagnostic log has no file name"))?;
        let destination = directory.join(filename);
        if destination.exists() {
            anyhow::bail!(
                "diagnostic destination already exists: {}",
                destination.display()
            );
        }

        inner.file.flush()?;
        inner.file.sync_all()?;
        let mut source = File::open(&inner.path)
            .with_context(|| format!("cannot reopen diagnostic log {}", inner.path.display()))?;
        let mut destination_file = private_file(&destination)?;
        std::io::copy(&mut source, &mut destination_file).with_context(|| {
            format!("cannot copy diagnostic log into {}", destination.display())
        })?;
        destination_file.flush()?;
        destination_file.sync_all()?;

        let original_path = inner.path.clone();
        let original_file = std::mem::replace(&mut inner.file, destination_file);
        inner.path = destination.clone();
        drop(original_file);
        if let Err(error) = std::fs::remove_file(&original_path) {
            // Do not silently leave a second diagnostic copy outside the
            // selected workspace. Roll back to the original path if removal
            // was denied, and remove the incomplete relocation target.
            let original_file = OpenOptions::new()
                .append(true)
                .open(&original_path)
                .with_context(|| {
                    format!("cannot restore diagnostic log after relocation failed: {error}")
                })?;
            let destination_file = std::mem::replace(&mut inner.file, original_file);
            inner.path = original_path;
            drop(destination_file);
            let _ = std::fs::remove_file(&destination);
            return Err(error).context("cannot remove the staged diagnostic log");
        }
        Ok(destination)
    }

    /// Register a value that may later appear inside an I/O error. This is
    /// used for credentials, custom addresses and user-selected paths before
    /// any operation involving them begins.
    fn register_redaction(&self, value: &str, replacement: &str) {
        if value.is_empty() || replacement.is_empty() {
            return;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if !inner.redactions.iter().any(|(known, _)| known == value) {
            inner
                .redactions
                .push((value.to_string(), replacement.to_string()));
            inner
                .redactions
                .sort_by_key(|item| std::cmp::Reverse(item.0.len()));
        }
    }

    pub fn add_redaction(&self, value: &str, replacement: &str) {
        if value.len() >= 3 {
            self.register_redaction(value, replacement);
        }
    }

    pub fn add_secret(&self, value: &str) {
        self.register_redaction(value, "<redacted-secret>");
    }

    pub fn add_path_redaction(&self, path: &Path, label: &str) {
        self.add_redaction(&path.to_string_lossy(), label);
        if let Ok(absolute) = std::path::absolute(path) {
            self.add_redaction(&absolute.to_string_lossy(), label);
        }
        if let Ok(canonical) = std::fs::canonicalize(path) {
            self.add_redaction(&canonical.to_string_lossy(), label);
        }
    }

    /// Best-effort by design: losing diagnostics must not change installer
    /// control flow, especially while a recovery operation is in progress.
    pub fn record(&self, event: &str, mut fields: Value) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        redact_value(&mut fields, &inner.redactions);
        let line = json!({
            "schema": 1,
            "time_unix_ms": unix_millis(),
            "session_id": inner.session_id,
            "event": event,
            "fields": fields,
        });
        if serde_json::to_writer(&mut inner.file, &line).is_ok() {
            let _ = inner.file.write_all(b"\n");
            let _ = inner.file.flush();
        }
    }

    pub fn record_error(&self, event: &str, error: &anyhow::Error) {
        let chain: Vec<String> = error.chain().map(ToString::to_string).collect();
        self.record(event, json!({ "error_chain": chain }));
    }
}

pub fn latest_log(directory: &Path) -> Option<PathBuf> {
    std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            (path.extension().and_then(|value| value.to_str()) == Some("jsonl"))
                .then_some((entry.metadata().ok()?.modified().ok()?, path))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_are_private_redacted_and_line_delimited() {
        let temp = tempfile::tempdir().unwrap();
        let log = DiagnosticLog::create(temp.path(), "test").unwrap();
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/example".into());
        log.record(
            "failure",
            json!({
                "message": format!("read {home}/private/file at install:0123456789:slot-a"),
            }),
        );
        log.add_secret("do-not-log-this-password");
        log.record(
            "secret_test",
            json!({ "message": "failure for do-not-log-this-password" }),
        );
        log.record(
            "unicode_truncation",
            json!({ "message": "é".repeat(MAX_STRING_BYTES) }),
        );
        let text = std::fs::read_to_string(log.path()).unwrap();
        assert!(!text.contains(&home));
        assert!(!text.contains("install:0123456789:slot-a"));
        assert!(!text.contains("do-not-log-this-password"));
        assert!(text
            .lines()
            .all(|line| serde_json::from_str::<Value>(line).is_ok()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(log.path()).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn diagnostics_retain_at_most_twenty_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let unrelated = temp.path().join("another-program.jsonl");
        std::fs::write(&unrelated, b"leave me alone\n").unwrap();
        for _ in 0..25 {
            let log = DiagnosticLog::create(temp.path(), "retention").unwrap();
            drop(log);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let count = std::fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("retention-"))
            })
            .count();
        assert_eq!(count, MAX_LOG_FILES);
        assert!(unrelated.exists());
    }

    #[test]
    fn a_live_log_can_move_to_the_selected_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let staging = temp.path().join("staging");
        let selected = temp.path().join("selected").join("logs");
        let log = DiagnosticLog::create(&staging, "relocation").unwrap();
        log.record("before_move", json!({ "sequence": 1 }));
        let original = log.path();

        let moved = log.relocate(&selected).unwrap();
        assert_eq!(log.path(), moved);
        assert!(moved.starts_with(&selected));
        assert!(!original.exists());

        log.record("after_move", json!({ "sequence": 2 }));
        let text = std::fs::read_to_string(moved).unwrap();
        assert!(text.contains("before_move"));
        assert!(text.contains("after_move"));
    }

    #[test]
    fn failed_inventory_text_never_exposes_the_complete_device_hash() {
        let roots = Vec::new();
        let hash = "a".repeat(64);
        let redacted = redact_string(
            &format!("inventory stopped after serial_hash={hash}\nroot_source=/dev/mmcblk0p3"),
            &roots,
        );
        assert!(!redacted.contains(&hash));
        assert!(redacted.contains("serial_hash=<device-id>"));
    }
}
