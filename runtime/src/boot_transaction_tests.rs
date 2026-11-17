// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Runs the tablet's boot transaction with the system commands replaced by
//! recorders. The transaction selects the Android slot and requests a restart;
//! the restart then ends the very session the script runs in. These tests pin
//! what a termination signal may and may not undo at each point.

use rm_android_installer_core::remote::BOOT_TRANSACTION_SCRIPT;
use std::path::PathBuf;
use std::process::Command;

struct Outcome {
    status: i32,
    stdout: String,
    log: PathBuf,
    error_count: PathBuf,
    _temporary: tempfile::TempDir,
}

impl Outcome {
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn error_count(&self) -> String {
        std::fs::read_to_string(&self.error_count)
            .unwrap()
            .trim()
            .to_string()
    }
}

/// `interrupt_at` names the `systemctl` call during which the session receives
/// the signals of a teardown; `refuse_restart` makes the restart request fail.
fn run(interrupt_at: &str, refuse_restart: bool) -> Outcome {
    let temporary = tempfile::tempdir().unwrap();
    let at = |name: &str| temporary.path().join(name);
    let (log, tool, root_state, error_count, boot_flow) = (
        at("calls"),
        at("rm-slotctl"),
        at("root_part"),
        at("errcnt"),
        at("boot_flow"),
    );
    std::fs::write(&root_state, "b\n").unwrap();
    std::fs::write(&error_count, "0\n").unwrap();
    std::fs::write(&boot_flow, "regular\n").unwrap();
    std::fs::write(
        &tool,
        format!(
            "#!/bin/sh\nprintf 'slotctl %s\\n' \"$1\" >> '{}'\n",
            log.display()
        ),
    )
    .unwrap();
    // The real script, with only the fixed paths of the slot tool and the
    // watchdog log pointed into the test directory.
    let transaction = BOOT_TRANSACTION_SCRIPT
        .replace("/tmp/rm-slotctl", tool.to_str().unwrap())
        .replace(
            "/tmp/rm-installer-boot-watchdog.log",
            at("watchdog.log").to_str().unwrap(),
        );
    let script = format!(
        r#"systemctl() {{
    printf 'systemctl %s\n' "$*" >> '{log}'
    if test "$*" = "$TEST_INTERRUPT_AT"; then kill -TERM $$; kill -HUP $$; fi
    case "$*" in
        '-q is-active xochitl.service') return 1 ;;
        '--no-block reboot') return "$TEST_RESTART_STATUS" ;;
    esac
    return 0
}}
sync() {{ :; }}
sleep() {{ command sleep 3; }}
sha256sum() {{ printf 'toolhash  %s\n' "$1"; }}
{transaction}"#,
        log = log.display()
    );
    let output = Command::new("sh")
        .args(["-c", &script, "rm-installer", "/dev/mmcblk0"])
        .arg(&root_state)
        .args(["b", "a", "chiappa:b->a"])
        .arg(&error_count)
        .args(["toolhash", "chiappa:restore-running:a->b"])
        .arg(&boot_flow)
        .env("TEST_INTERRUPT_AT", interrupt_at)
        .env(
            "TEST_RESTART_STATUS",
            if refuse_restart { "1" } else { "0" },
        )
        .output()
        .unwrap();
    Outcome {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        log,
        error_count,
        _temporary: temporary,
    }
}

#[test]
fn a_restart_that_ends_the_session_keeps_the_selection() {
    for interrupt_at in ["never", "--no-block reboot"] {
        let outcome = run(interrupt_at, false);
        let calls = outcome.calls();
        assert_eq!(outcome.status, 0, "{interrupt_at}: {calls}");
        assert!(outcome.stdout.contains("RMINSTALLER_REBOOT_QUEUED"));
        assert!(calls.contains("slotctl select"));
        assert!(calls.contains("systemctl --no-block reboot"));
        // Nothing may undo the selection, restore the counter or restart the
        // stock interface while the restart is under way.
        assert!(!calls.contains("slotctl restore-running"), "{calls}");
        assert!(
            !calls.contains("systemctl start xochitl.service"),
            "{calls}"
        );
        assert!(!calls.contains("systemctl unmask"), "{calls}");
        assert_eq!(outcome.error_count(), "2");
    }
}

#[test]
fn a_restart_that_never_happens_is_undone_by_the_watchdog() {
    // The test never restarts, so the stock slot is still the running one
    // when the watchdog wakes: it must then restore stock on its own.
    let outcome = run("--no-block reboot", false);
    assert!(!outcome.calls().contains("slotctl restore-running"));
    // Wait for the watchdog's last action rather than for a fixed time: how
    // long its commands take depends on how busy the machine is.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let calls = loop {
        let calls = outcome.calls();
        if calls.contains("systemctl start xochitl.service")
            || std::time::Instant::now() >= deadline
        {
            break calls;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(
        calls.matches("slotctl restore-running").count(),
        1,
        "{calls}"
    );
    assert!(calls.contains("systemctl start xochitl.service"), "{calls}");
    assert_eq!(outcome.error_count(), "0");
}

#[test]
fn a_refused_restart_request_is_rolled_back() {
    let outcome = run("never", true);
    let calls = outcome.calls();
    assert_eq!(outcome.status, 47, "{calls}");
    assert!(!outcome.stdout.contains("RMINSTALLER_REBOOT_QUEUED"));
    assert_eq!(
        calls.matches("slotctl restore-running").count(),
        1,
        "{calls}"
    );
    assert!(calls.contains("systemctl start xochitl.service"));
    assert_eq!(outcome.error_count(), "0");
}

#[test]
fn an_interruption_before_the_selection_rolls_back_and_stops() {
    let outcome = run("stop xochitl.service", false);
    let calls = outcome.calls();
    assert_eq!(outcome.status, 48, "{calls}");
    assert!(!outcome.stdout.contains("RMINSTALLER_REBOOT_QUEUED"));
    // The script must end with the rollback, not carry on to select and restart.
    assert!(!calls.contains("slotctl select"), "{calls}");
    assert!(!calls.contains("systemctl --no-block reboot"), "{calls}");
    assert!(calls.contains("systemctl unmask --runtime"));
    assert_eq!(outcome.error_count(), "0");
}
