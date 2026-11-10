// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Hashing local files.
//!
//! Split out because several callers need it for different reasons: the
//! executor re-verifies an artifact immediately before it is installed, the
//! shells compute the digest of a file the user picked from disk, and the
//! composition derives a per-file checksum list from the payload archive.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncReadExt;

/// Open one existing regular file without following a final symbolic link or
/// Windows reparse point. Callers hash and transfer the returned handle, so a
/// redirected cache entry cannot silently substitute another local file.
pub(crate) fn open_regular_file(path: &Path) -> Result<tokio::fs::File> {
    let path_metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("cannot inspect {}", path.display()))?;
    if path_metadata.file_type().is_symlink() || !path_metadata.is_file() {
        bail!("{} is not a non-redirected regular file", path.display());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if path_metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("{} is a filesystem redirection", path.display());
        }
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    if !opened_metadata.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened_metadata.dev() != path_metadata.dev()
            || opened_metadata.ino() != path_metadata.ino()
        {
            bail!("{} changed while it was being opened", path.display());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if opened_metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("{} is a filesystem redirection", path.display());
        }
    }
    Ok(tokio::fs::File::from_std(file))
}

/// Read `path` and return its lowercase hex sha256, calling `on_progress` with
/// (bytes read so far, total bytes) as it goes.
///
/// Progress is advisory: the callback may not fail, exactly as
/// [`crate::ProgressSink`] may not.
pub async fn sha256_file_with_progress(
    path: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<String> {
    let mut file = open_regular_file(path)?;
    let total = file.metadata().await?.len();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut done = 0u64;
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        done += read as u64;
        on_progress(done, total);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub async fn sha256_file(path: &Path) -> Result<String> {
    sha256_file_with_progress(path, |_, _| {}).await
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

// The only test here is Unix-only; gating the whole module keeps the Windows
// build free of an unused-import warning, which its warnings-as-errors CI job
// treats as a failure.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hashing_refuses_symbolic_links() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let target = temporary.path().join("target.bin");
        let link = temporary.path().join("cache.bin");
        std::fs::write(&target, b"must not be read through a redirect").unwrap();
        symlink(&target, &link).unwrap();
        let error = sha256_file(&link).await.unwrap_err();
        assert!(error.to_string().contains("non-redirected"), "{error:#}");
    }
}
