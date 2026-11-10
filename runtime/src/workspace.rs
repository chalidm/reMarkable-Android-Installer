// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Persistent files owned by one user-selected installation workspace.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

const MANAGED_DIRECTORY: &str = "reMarkable-Android";
const DOWNLOADS_DIRECTORY: &str = "downloads";
const RUNS_DIRECTORY: &str = "runs";

fn refuse_redirected_components(path: &Path) -> Result<()> {
    use std::path::Component;
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        // A drive prefix and a volume root cannot themselves carry a
        // redirection, and a bare prefix is not an inspectable path at all:
        // on Windows a canonicalized path starts with the verbatim prefix
        // `\\?\\C:`, which is a device path rather than a directory.
        // Inspecting it failed for every chosen folder. Only the named
        // components below can actually be a symlink or a reparse point.
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("cannot inspect workspace path"),
        };
        if metadata.file_type().is_symlink() {
            bail!(
                "installation workspace contains a symbolic link: {}",
                current.display()
            );
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                bail!(
                    "installation workspace contains a filesystem redirection: {}",
                    current.display()
                );
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_private_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("cannot protect {}", path.display()))
}

#[cfg(windows)]
fn make_private_directory(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        SetFileSecurityW, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR,
    };

    // Protected DACL: the current owner and LocalSystem retain full control;
    // inherited entries (including broad Users/Everyone grants) are removed.
    // OI/CI carries the same boundary into every payload, backup and log file.
    let sddl: Vec<u16> = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;OW)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("cannot build permissions for {}", path.display()));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let applied = unsafe {
        SetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    unsafe {
        let _ = LocalFree(descriptor);
    }
    if applied == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("cannot protect {}", path.display()));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn make_private_directory(_path: &Path) -> Result<()> {
    bail!("this host platform cannot protect an installation workspace")
}

#[cfg(windows)]
fn require_local_fixed_volume(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

    let canonical = std::fs::canonicalize(path)?;
    let letter = match canonical.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => bail!("network and device paths cannot hold installation files"),
        },
        _ => bail!("installation workspace has no local drive"),
    };
    let root = format!("{}:\\", letter as char);
    let wide: Vec<u16> = std::ffi::OsStr::new(&root)
        .encode_wide()
        .chain(Some(0))
        .collect();
    if unsafe { GetDriveTypeW(wide.as_ptr()) } != DRIVE_FIXED {
        bail!("installation files require a fixed local drive")
    }
    Ok(())
}

#[cfg(not(windows))]
fn require_local_fixed_volume(_path: &Path) -> Result<()> {
    Ok(())
}

/// `std::fs::canonicalize` returns the verbatim `\\?\\C:\\...` form on Windows.
/// Keep the ordinary `C:\\...` form instead: it is what the permission call,
/// the user interface and the folder opener all expect, and it avoids every
/// verbatim-path edge case in the Win32 APIs used below.
#[cfg(windows)]
fn simplify_verbatim(path: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path;
    };
    let Prefix::VerbatimDisk(letter) = prefix.kind() else {
        return path;
    };
    let mut simplified = PathBuf::from(format!("{}:\\", letter as char));
    for component in components {
        if matches!(component, Component::RootDir) {
            continue;
        }
        simplified.push(component.as_os_str());
    }
    simplified
}

#[cfg(not(windows))]
fn simplify_verbatim(path: PathBuf) -> PathBuf {
    path
}

fn create_private_directory(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))?;
    refuse_redirected_components(path)?;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_dir() {
        bail!("{} is not a directory", path.display());
    }
    make_private_directory(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationWorkspace {
    /// Shared download cache guarded by the signed manifest's size and hash.
    pub downloads: PathBuf,
    /// Unique container for this installer session.
    pub run: PathBuf,
    /// Never-reused destination for this session's stock-root backup.
    pub backup: PathBuf,
    /// Never-reused destination for this session's diagnostic log.
    pub logs: PathBuf,
}

impl InstallationWorkspace {
    pub fn allocate(root: &Path, session_id: &str) -> Result<Self> {
        if !root.is_absolute() {
            bail!("installation workspace must be an absolute path");
        }
        std::fs::create_dir_all(root)
            .with_context(|| format!("cannot create installation workspace {}", root.display()))?;
        refuse_redirected_components(root)?;
        let root = simplify_verbatim(std::fs::canonicalize(root).with_context(|| {
            format!("cannot resolve installation workspace {}", root.display())
        })?);
        require_local_fixed_volume(&root)?;
        let root = root.join(MANAGED_DIRECTORY);
        create_private_directory(&root)?;
        let runs = root.join(RUNS_DIRECTORY);
        create_private_directory(&runs)?;
        let downloads = root.join(DOWNLOADS_DIRECTORY);
        create_private_directory(&downloads)?;
        let safe_id: String = session_id
            .chars()
            .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
            .collect();
        let stem = if safe_id.is_empty() {
            format!("install-{}", crate::diagnostics::unix_millis())
        } else {
            format!("install-{safe_id}")
        };
        for suffix in 0..10_000u32 {
            let name = if suffix == 0 {
                stem.clone()
            } else {
                format!("{stem}-{suffix}")
            };
            let run = runs.join(name);
            match std::fs::create_dir(&run) {
                Ok(()) => {
                    make_private_directory(&run)?;
                    return Ok(Self {
                        downloads,
                        backup: run.join("backup"),
                        logs: run.join("logs"),
                        run,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error).context("cannot create a unique run folder"),
            }
        }
        anyhow::bail!("could not allocate a unique installation run folder")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_are_shared_but_backup_and_log_runs_are_unique() {
        let temp = tempfile::tempdir().unwrap();
        let selected = temp.path().join("selected");
        let first = InstallationWorkspace::allocate(&selected, "123-456").unwrap();
        let second = InstallationWorkspace::allocate(&selected, "123-456").unwrap();

        let managed = selected.join(MANAGED_DIRECTORY);
        assert_eq!(first.downloads, managed.join("downloads"));
        assert_eq!(first.downloads, second.downloads);
        assert_ne!(first.run, second.run);
        assert_ne!(first.backup, second.backup);
        assert_ne!(first.logs, second.logs);
        assert_eq!(first.backup, first.run.join("backup"));
        assert_eq!(first.logs, first.run.join("logs"));
    }

    #[test]
    fn a_canonicalized_root_is_accepted() {
        // On Windows canonicalize yields a verbatim `\\?\\C:\\...` path. Walking
        // its components used to try to inspect the bare `\\?\\C:` prefix and
        // failed with "cannot inspect workspace path" for every folder.
        let temp = tempfile::tempdir().unwrap();
        let selected = temp.path().join("selected");
        std::fs::create_dir_all(&selected).unwrap();
        let canonical = std::fs::canonicalize(&selected).unwrap();
        let workspace = InstallationWorkspace::allocate(&canonical, "session-1")
            .expect("a canonicalized workspace root must be usable");
        assert!(workspace.downloads.is_dir());
        assert!(workspace.run.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn redirected_workspace_is_rejected() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("real");
        std::fs::create_dir(&target).unwrap();
        let redirected = temp.path().join("redirected");
        symlink(&target, &redirected).unwrap();
        let error = InstallationWorkspace::allocate(&redirected, "session").unwrap_err();
        assert!(error.to_string().contains("symbolic link"));
    }
}
