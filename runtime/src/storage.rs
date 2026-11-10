// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Host storage gates for downloads and the inactive-root backup.

use anyhow::{anyhow, bail, Context, Result};
use rm_android_installer_core as core;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const BACKUP_HEADROOM: u64 = 512 * 1024 * 1024;
const DOWNLOAD_HEADROOM: u64 = 256 * 1024 * 1024;

#[cfg(unix)]
fn statvfs_field_u64(value: impl TryInto<u64>) -> Result<u64> {
    value
        .try_into()
        .map_err(|_| anyhow!("statvfs returned a value outside the u64 range"))
}

#[cfg(unix)]
fn volume_identity(path: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    Ok(format!("unix-device:{}", std::fs::metadata(path)?.dev()))
}

#[cfg(windows)]
fn volume_identity(path: &Path) -> Result<String> {
    use std::path::Component;
    let canonical = std::fs::canonicalize(path)?;
    match canonical.components().next() {
        Some(Component::Prefix(prefix)) => Ok(format!("windows-volume:{:?}", prefix.kind())),
        _ => bail!("{} has no Windows volume prefix", canonical.display()),
    }
}

#[cfg(unix)]
fn available_space(path: &Path) -> Result<u64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| anyhow!("storage path contains a NUL byte"))?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a live NUL-terminated string and `stats` points to a
    // correctly sized writable `statvfs` object. The return value is checked
    // before the object is assumed initialized.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: a zero return from statvfs initializes the output structure.
    let stats = unsafe { stats.assume_init() };
    let available_blocks = statvfs_field_u64(stats.f_bavail)?;
    let fragment_size = statvfs_field_u64(stats.f_frsize)?;
    Ok(available_blocks.saturating_mul(fragment_size))
}

#[cfg(windows)]
fn available_space(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // SAFETY: `wide` is NUL terminated and `available` is a writable u64. The
    // optional total/free outputs are intentionally null.
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(available)
}

#[cfg(not(any(unix, windows)))]
fn volume_identity(_path: &Path) -> Result<String> {
    bail!("this host platform is not supported by the storage safety gate")
}

#[cfg(not(any(unix, windows)))]
fn available_space(_path: &Path) -> Result<u64> {
    bail!("this host platform is not supported by the storage safety gate")
}

fn prepare_directory(path: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))?;
    std::fs::canonicalize(path).with_context(|| format!("cannot resolve {}", path.display()))
}

/// Refuse before downloads or tablet writes unless the complete operation fits.
/// Requirements sharing a volume are summed, so cache + the selected backup
/// cannot independently pass against the same free bytes.
pub fn validate_install_storage(
    plan: &core::Plan,
    facts: &core::DeviceFacts,
    cache_dir: &Path,
    primary_backup_dir: &Path,
) -> Result<()> {
    if plan.kind != core::PlanKind::Install {
        return Ok(());
    }
    let cache = prepare_directory(cache_dir)?;
    let primary = prepare_directory(primary_backup_dir)?;

    let root_bytes = facts.root_bytes(facts.target_slot());
    let download_bytes = plan.steps.iter().try_fold(0u64, |total, step| {
        if let core::Step::Download {
            size_bytes,
            local_path: None,
            ..
        } = step
        {
            total
                .checked_add(*size_bytes)
                .ok_or_else(|| anyhow!("download size overflow"))
        } else {
            Ok(total)
        }
    })?;

    let targets = vec![
        (
            cache,
            download_bytes.saturating_add(DOWNLOAD_HEADROOM),
            "downloads",
        ),
        (
            primary,
            root_bytes.saturating_add(BACKUP_HEADROOM),
            "inactive-root backup",
        ),
    ];
    let mut volumes: BTreeMap<String, (PathBuf, u64, Vec<&str>)> = BTreeMap::new();
    for (path, bytes, label) in targets {
        let identity = volume_identity(&path)?;
        let entry = volumes.entry(identity).or_insert((path, 0, Vec::new()));
        entry.1 = entry
            .1
            .checked_add(bytes)
            .ok_or_else(|| anyhow!("host storage requirement overflow"))?;
        entry.2.push(label);
    }
    for (_, (path, required, labels)) in volumes {
        let available = available_space(&path)?;
        if available < required {
            bail!(
                "not enough host space on {} for {}: {:.1} GiB available, {:.1} GiB required including safety headroom",
                path.display(),
                labels.join(" + "),
                available as f64 / 1024.0 / 1024.0 / 1024.0,
                required as f64 / 1024.0 / 1024.0 / 1024.0,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn statvfs_fields_normalize_across_unix_widths() {
        assert_eq!(statvfs_field_u64(7u32).unwrap(), 7);
        assert_eq!(statvfs_field_u64(9u64).unwrap(), 9);
    }

    #[test]
    fn directories_on_the_same_volume_share_one_storage_budget() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        assert_eq!(volume_identity(&a).unwrap(), volume_identity(&b).unwrap());
    }
}
