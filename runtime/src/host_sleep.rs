// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Operation-scoped host power requests. These do not change power settings,
//! hold the display awake, or replace the separate tablet awake guard.

use anyhow::{Context, Result};
use std::future::Future;
use std::time::Duration;

use crate::DiagnosticLog;

const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const REASON: &str = "Installing or recovering Android on a USB-connected reMarkable tablet";
pub const WSL_WARNING: &str = "WSL detected: automatic computer-sleep protection is disabled. Make sure Windows stays awake throughout installation, backup, recovery and reboot. Disable automatic sleep in Windows, keep the computer plugged into power and the laptop lid open, and do not sleep, hibernate or shut down until the installer finishes.";
pub const HOST_SLEEP_ERROR: &str = "Cannot enable automatic computer-sleep protection. The operation was not started. Keep the computer plugged in and its lid open, check the OS power-management service or policy, then try again. Open the active log for details.";

/// Detect the Linux runtime, not the build machine or caller-controlled WSL
/// environment variables. This still works when Windows interop is disabled.
/// Missing kernel information is NOT an opt-out on ordinary Linux.
pub fn is_wsl() -> bool {
    #[cfg(target_os = "linux")]
    {
        static DETECTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *DETECTED.get_or_init(|| {
            kernel_is_wsl(
                &std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default(),
                &std::fs::read_to_string("/proc/version").unwrap_or_default(),
            )
        })
    }
    #[cfg(not(target_os = "linux"))]
    false
}

#[cfg(any(target_os = "linux", test))]
fn kernel_is_wsl(release: &str, version: &str) -> bool {
    release.to_ascii_lowercase().contains("microsoft")
        || version.to_ascii_lowercase().contains("microsoft")
}

/// Own the OS resource directly (no detached helper). Dropping a future,
/// returning an error, or normal completion releases it; process exit closes
/// the underlying handle/assertion/descriptor as well. Not thread-affine:
/// Tokio can move a suspended operation between worker threads. Under WSL,
/// the guard is intentionally inert and warns that host power is user-managed.
#[must_use = "keep the guard alive until the operation finishes"]
pub struct HostSleepGuard {
    lease: Option<Box<dyn Send>>,
    diagnostics: Option<DiagnosticLog>,
    scope: &'static str,
}

impl HostSleepGuard {
    pub async fn acquire(diagnostics: Option<&DiagnosticLog>, scope: &'static str) -> Result<Self> {
        Self::acquire_for_environment(diagnostics, scope, is_wsl(), platform::BACKEND, async {
            let lease = platform::acquire().await?;
            Ok(Box::new(lease) as Box<dyn Send>)
        })
        .await
    }

    async fn acquire_for_environment(
        diagnostics: Option<&DiagnosticLog>,
        scope: &'static str,
        wsl: bool,
        backend: &'static str,
        acquire: impl Future<Output = Result<Box<dyn Send>>>,
    ) -> Result<Self> {
        if wsl {
            // Explicit product policy: do not call logind, launch a Windows
            // helper, require interop, or claim an inhibitor was acquired.
            // The GUI displays the same warning; stderr covers CLI callers.
            eprintln!("Warning: {WSL_WARNING}");
            if let Some(log) = diagnostics {
                log.record(
                    "host_sleep_inhibitor_skipped",
                    serde_json::json!({
                        "scope": scope, "backend": "wsl_manual_power_management",
                        "reason": "wsl_detected", "automatic_protection": false,
                        "persistent_change": false, "warning": WSL_WARNING,
                    }),
                );
            }
            return Ok(Self {
                lease: None,
                diagnostics: None,
                scope,
            });
        }
        Self::acquire_with(diagnostics, scope, backend, acquire).await
    }

    async fn acquire_with(
        diagnostics: Option<&DiagnosticLog>,
        scope: &'static str,
        backend: &'static str,
        acquire: impl Future<Output = Result<Box<dyn Send>>>,
    ) -> Result<Self> {
        if let Some(log) = diagnostics {
            log.record(
                "host_sleep_inhibitor_requested",
                serde_json::json!({ "scope": scope, "backend": backend }),
            );
        }
        let result = tokio::time::timeout(ACQUIRE_TIMEOUT, acquire)
            .await
            .context("host power-management service did not respond within 10 seconds")
            .and_then(|result| result);
        match result {
            Ok(lease) => {
                if let Some(log) = diagnostics {
                    log.record(
                        "host_sleep_inhibitor_active",
                        serde_json::json!({
                            "scope": scope, "backend": backend,
                            "persistent_change": false, "display_sleep_allowed": true,
                            "requires_external_power_and_open_lid": true,
                        }),
                    );
                }
                Ok(Self {
                    lease: Some(lease),
                    diagnostics: diagnostics.cloned(),
                    scope,
                })
            }
            Err(error) => {
                if let Some(log) = diagnostics {
                    log.record_error("host_sleep_inhibitor_failed", &error);
                }
                Err(error.context(HOST_SLEEP_ERROR))
            }
        }
    }
}

impl Drop for HostSleepGuard {
    fn drop(&mut self) {
        // Release before reporting it. Each operation owns an independent
        // request; one completed operation cannot clear another one's lock.
        drop(self.lease.take());
        if let Some(log) = &self.diagnostics {
            log.record(
                "host_sleep_inhibitor_released",
                serde_json::json!({ "scope": self.scope }),
            );
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Power::{
        PowerClearRequest, PowerCreateRequest, PowerRequestExecutionRequired,
        PowerRequestSystemRequired, PowerSetRequest,
    };
    use windows_sys::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
    use windows_sys::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };

    pub const BACKEND: &str = "windows_power_request";

    pub struct Lease {
        handle: OwnedHandle,
        system: bool,
        execution: bool,
    }

    pub async fn acquire() -> Result<Lease> {
        let mut reason: Vec<u16> = REASON.encode_utf16().chain(Some(0)).collect();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: reason.as_mut_ptr(),
            },
        };
        // SAFETY: context and its nul-terminated string live through the call.
        let handle = unsafe { PowerCreateRequest(&context) };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("PowerCreateRequest failed");
        }
        let mut lease = Lease {
            // SAFETY: a newly created, uniquely owned kernel handle.
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
            system: false,
            execution: false,
        };
        // Power requests are handle-scoped, unlike the thread-affine
        // SetThreadExecutionState API. Never request display/away mode.
        // SAFETY: this live handle came from PowerCreateRequest.
        if unsafe { PowerSetRequest(lease.handle.as_raw_handle(), PowerRequestSystemRequired) } == 0
        {
            return Err(std::io::Error::last_os_error()).context("system sleep request failed");
        }
        lease.system = true;
        // SAFETY: same live request handle.
        if unsafe { PowerSetRequest(lease.handle.as_raw_handle(), PowerRequestExecutionRequired) }
            == 0
        {
            return Err(std::io::Error::last_os_error()).context("execution power request failed");
        }
        lease.execution = true;
        Ok(lease)
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            // SAFETY: the handle remains live until OwnedHandle drops after
            // this method. Clear only requests that actually succeeded.
            unsafe {
                if self.execution {
                    PowerClearRequest(self.handle.as_raw_handle(), PowerRequestExecutionRequired);
                }
                if self.system {
                    PowerClearRequest(self.handle.as_raw_handle(), PowerRequestSystemRequired);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::ffi::{c_char, c_void, CString};

    pub const BACKEND: &str = "macos_iopm_assertion";
    type CFStringRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFRelease(value: *const c_void);
    }
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    struct CfString(CFStringRef);
    impl CfString {
        fn new(text: &str) -> Result<Self> {
            let text = CString::new(text)?;
            // SAFETY: valid C string; null selects the default allocator.
            // 0x08000100 is kCFStringEncodingUTF8.
            let value =
                unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), 0x08000100) };
            anyhow::ensure!(!value.is_null(), "cannot allocate power assertion text");
            Ok(Self(value))
        }
    }
    impl Drop for CfString {
        fn drop(&mut self) {
            // SAFETY: uniquely owned result of CFStringCreateWithCString.
            unsafe { CFRelease(self.0) };
        }
    }

    pub struct Lease(u32);
    pub async fn acquire() -> Result<Lease> {
        // kIOPMAssertionTypePreventUserIdleSystemSleep. Does not hold the
        // display on or override lid-close, explicit sleep, or low battery.
        let kind = CfString::new("PreventUserIdleSystemSleep")?;
        let name = CfString::new(REASON)?;
        let mut id = 0;
        // SAFETY: both CF strings and the output pointer are valid. Level 255
        // is kIOPMAssertionLevelOn. No CF references survive this function.
        let status = unsafe { IOPMAssertionCreateWithName(kind.0, 255, name.0, &mut id) };
        anyhow::ensure!(status == 0, "IOPMAssertionCreateWithName failed: {status}");
        Ok(Lease(id))
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            // SAFETY: this ID was acquired successfully and is released once.
            unsafe { IOPMAssertionRelease(self.0) };
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    pub const BACKEND: &str = "linux_logind_inhibit";

    pub struct Lease {
        // logind ties the inhibitor to the fd's lifetime, not to a subprocess
        // or a change to persistent power settings.
        _fd: zbus::zvariant::OwnedFd,
    }

    pub async fn acquire() -> Result<Lease> {
        let bus = zbus::Connection::system()
            .await
            .context("cannot connect to the system bus")?;
        let reply = bus
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "Inhibit",
                // sleep covers desktop-initiated idle suspend without inhibiting
                // screen blanking/locking. Do not block shutdown or lid handling.
                &("sleep", "reMarkable Android installer", REASON, "block"),
            )
            .await
            .context("logind refused the sleep inhibitor")?;
        let fd = reply.body().deserialize::<zbus::zvariant::OwnedFd>()?;
        Ok(Lease { _fd: fd })
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;
    pub const BACKEND: &str = "unsupported";
    pub async fn acquire() -> Result<()> {
        anyhow::bail!("host sleep protection is not supported on this operating system")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct MockLease(Arc<AtomicUsize>);
    impl Drop for MockLease {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn detects_wsl1_and_wsl2_but_not_regular_or_unknown_linux() {
        assert!(kernel_is_wsl("4.4.0-19041-Microsoft", ""));
        assert!(kernel_is_wsl("6.18.33.2-microsoft-standard-WSL2", ""));
        assert!(kernel_is_wsl(
            "",
            "Linux version 5.15.0-MICROSOFT-standard-WSL2"
        ));
        assert!(!kernel_is_wsl("6.8.0-90-generic", "Ubuntu Linux"));
        assert!(!kernel_is_wsl("", ""));
    }

    #[tokio::test]
    async fn wsl_skips_the_native_service_without_claiming_active_or_released() {
        let dir = tempfile::tempdir().unwrap();
        let log = DiagnosticLog::create(dir.path(), "test").unwrap();
        let guard = HostSleepGuard::acquire_for_environment(
            Some(&log),
            "recovery_review",
            true,
            "must_not_run",
            async { panic!("WSL must not attempt a power service or helper") },
        )
        .await
        .unwrap();
        assert!(guard.lease.is_none());
        drop(guard);
        let rows: Vec<serde_json::Value> = std::fs::read_to_string(log.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2); // session_started + the explicit skip
        assert_eq!(rows[1]["event"], "host_sleep_inhibitor_skipped");
        assert_eq!(rows[1]["fields"]["automatic_protection"], false);
        assert_eq!(rows[1]["fields"]["warning"], WSL_WARNING);
    }

    #[tokio::test]
    async fn non_wsl_service_denial_still_stops_the_operation() {
        let error = HostSleepGuard::acquire_for_environment(None, "test", false, "mock", async {
            anyhow::bail!("permission denied")
        })
        .await
        .err()
        .unwrap();
        assert!(format!("{error:#}").contains("permission denied"));
        assert!(error.to_string().contains("operation was not started"));
    }

    async fn guard(drops: Arc<AtomicUsize>, log: Option<&DiagnosticLog>) -> HostSleepGuard {
        HostSleepGuard::acquire_with(log, "test", "mock", async {
            Ok(Box::new(MockLease(drops)) as Box<dyn Send>)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn releases_on_success_error_and_independent_overlapping_operations() {
        let drops = Arc::new(AtomicUsize::new(0));
        let outer = guard(drops.clone(), None).await;
        let result: Result<()> = async {
            let _inner = guard(drops.clone(), None).await;
            anyhow::bail!("operation failed");
        }
        .await;
        assert!(result.is_err());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        drop(outer);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn releases_when_operation_future_is_cancelled() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (ready, started) = tokio::sync::oneshot::channel();
        let cloned = drops.clone();
        let task = tokio::spawn(async move {
            let _guard = guard(cloned, None).await;
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        started.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn acquisition_timeout_and_denial_are_fail_closed() {
        let denied = HostSleepGuard::acquire_with(None, "test", "mock", async {
            anyhow::bail!("permission denied");
        })
        .await
        .err()
        .unwrap();
        assert!(denied.to_string().contains("operation was not started"));
        let started = tokio::time::Instant::now();
        let timed_out = HostSleepGuard::acquire_with(None, "test", "mock", std::future::pending())
            .await
            .err()
            .unwrap();
        assert!(format!("{timed_out:#}").contains("10 seconds"));
        assert_eq!(started.elapsed(), ACQUIRE_TIMEOUT);
    }

    #[tokio::test]
    async fn records_acquisition_and_release_without_host_identity() {
        let dir = tempfile::tempdir().unwrap();
        let log = DiagnosticLog::create(dir.path(), "test").unwrap();
        drop(guard(Arc::new(AtomicUsize::new(0)), Some(&log)).await);
        let rows: Vec<serde_json::Value> = std::fs::read_to_string(log.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let events: Vec<_> = rows
            .iter()
            .map(|row| row["event"].as_str().unwrap())
            .collect();
        assert!(events.ends_with(&[
            "host_sleep_inhibitor_requested",
            "host_sleep_inhibitor_active",
            "host_sleep_inhibitor_released"
        ]));
        let active = &rows[rows.len() - 2]["fields"];
        assert_eq!(active["display_sleep_allowed"], true);
        assert_eq!(active["persistent_change"], false);
    }

    #[tokio::test]
    #[ignore = "requires a native desktop power service; never suspends the host"]
    async fn native_power_request_can_be_acquired_and_released() {
        let _guard = HostSleepGuard::acquire(None, "native_test").await.unwrap();
    }
}
