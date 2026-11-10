// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Small cross-process locks for persistent security state.

use anyhow::{bail, Context, Result};
use std::path::Path;

pub(crate) struct StateFileLock {
    file: std::fs::File,
}

impl StateFileLock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let parent = path.parent().context("security-state lock has no parent")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("cannot protect {}", parent.display()))?;
        }

        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options
            .open(path)
            .with_context(|| format!("cannot open security-state lock {}", path.display()))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            bail!(
                "security-state lock {} is not a regular file",
                path.display()
            );
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                bail!("security-state lock {} is a reparse point", path.display());
            }
        }
        file.lock()
            .with_context(|| format!("cannot lock security state {}", path.display()))?;
        Ok(Self { file })
    }
}

impl Drop for StateFileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
