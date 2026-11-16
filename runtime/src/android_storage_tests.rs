// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//! Runs the tablet's storage script against real ext4 images. The images are
//! built and damaged with e2fsprogs alone, so no root or loop mount is needed;
//! only the reported ownership and the folder the script may touch are
//! replaced. A machine without e2fsprogs skips these tests.

use rm_android_installer_core::remote::ANDROID_STORAGE_FUNCTIONS;
use std::path::{Path, PathBuf};
use std::process::Command;

const SIZE: u64 = 32 * 1024 * 1024;
const TOOL_PATH: &str = "/usr/sbin:/sbin:/usr/bin:/bin";

fn tools_available() -> bool {
    ["mkfs.ext4", "e2fsck", "debugfs"].iter().all(|tool| {
        TOOL_PATH
            .split(':')
            .any(|directory| Path::new(directory).join(tool).is_file())
    })
}

struct Tablet {
    _temporary: tempfile::TempDir,
    base: PathBuf,
    image: PathBuf,
}

struct Run {
    status: i32,
    stdout: String,
}

impl Tablet {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("remarkable-android");
        let image = base.join("android13").join("android-data.ext4");
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        Self {
            _temporary: temporary,
            base,
            image,
        }
    }

    /// The real script, with the base folder pointed at the test directory
    /// and root ownership reported for files this user owns. `extra` can
    /// replace further functions, for example to simulate an attached image.
    fn run(&self, mode: &str, size: u64, extra: &str) -> Run {
        let script = format!(
            "{ANDROID_STORAGE_FUNCTIONS}\n\
             storage_base='{}'\n\
             storage_shape() {{ value=$(stat -c '%s:%a' \"$1\") || return; printf '%s:0:0:%s\\n' \"${{value%%:*}}\" \"${{value##*:}}\"; }}\n\
             chown() {{ :; }}\n\
             {extra}\n\
             android_storage_main \"$@\"\n",
            self.base.display()
        );
        let output = Command::new("sh")
            .args(["-c", &script, "rm-installer", mode])
            .arg(&self.image)
            .arg(size.to_string())
            .arg("RM_ANDROID_DATA")
            .env("PATH", TOOL_PATH)
            .output()
            .unwrap();
        Run {
            status: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
        }
    }

    fn create(&self) {
        let made = self.run("create", SIZE, "");
        assert_eq!(made.status, 0, "{}", made.stdout);
        assert!(made.stdout.contains("RMINSTALLER_STORAGE_CREATED"));
    }

    fn debugfs(&self, commands: &str) {
        let script = self.base.join("commands");
        std::fs::write(&script, commands).unwrap();
        let status = Command::new("debugfs")
            .arg("-w")
            .arg("-f")
            .arg(&script)
            .arg(&self.image)
            .env("PATH", TOOL_PATH)
            .current_dir(&self.base)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
    }

    fn read_only_check(&self) -> i32 {
        Command::new("e2fsck")
            .arg("-fn")
            .arg(&self.image)
            .env("PATH", TOOL_PATH)
            .output()
            .unwrap()
            .status
            .code()
            .unwrap()
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.image).unwrap()
    }

    /// The state an Android session leaves when it ends without a shutdown:
    /// a file that was deleted while open, still on the orphan list.
    fn end_session_without_shutdown(&self) {
        std::fs::write(self.base.join("open-file"), b"app data").unwrap();
        self.debugfs("write open-file f\nsif f links_count 0\nunlink f\nssv last_orphan 12\n");
        assert_eq!(
            self.read_only_check() & 4,
            4,
            "fixture must fail a read-only check"
        );
    }
}

#[test]
fn a_new_image_is_created_and_a_sound_one_is_kept_without_a_single_write() {
    if !tools_available() {
        eprintln!("skipped: e2fsprogs is not installed");
        return;
    }
    let tablet = Tablet::new();
    assert!(tablet
        .run("check", SIZE, "")
        .stdout
        .contains("RMINSTALLER_STORAGE_ABSENT"));
    tablet.create();
    assert_eq!(std::fs::metadata(&tablet.image).unwrap().len(), SIZE);
    let before = tablet.bytes();
    for mode in ["check", "create"] {
        let kept = tablet.run(mode, SIZE, "");
        assert_eq!(kept.status, 0);
        assert!(
            kept.stdout.contains("RMINSTALLER_STORAGE_KEPT"),
            "{}",
            kept.stdout
        );
        assert!(kept.stdout.contains("check=0 repair=none verify=none"));
    }
    assert!(
        tablet.bytes() == before,
        "a sound image must not be modified"
    );
}

#[test]
fn an_image_left_by_an_unclean_session_is_repaired_and_kept() {
    if !tools_available() {
        eprintln!("skipped: e2fsprogs is not installed");
        return;
    }
    for mode in ["check", "create"] {
        let tablet = Tablet::new();
        tablet.create();
        tablet.end_session_without_shutdown();
        let repaired = tablet.run(mode, SIZE, "");
        assert_eq!(repaired.status, 0, "{}", repaired.stdout);
        assert!(repaired.stdout.contains("RMINSTALLER_STORAGE_REPAIRED"));
        assert!(repaired.stdout.contains("verify=0"), "{}", repaired.stdout);
        assert_eq!(tablet.read_only_check(), 0);
        // Settling it again finds nothing left to do.
        assert!(tablet
            .run(mode, SIZE, "")
            .stdout
            .contains("RMINSTALLER_STORAGE_KEPT"));
    }
}

#[test]
fn damage_that_needs_a_decision_stops_without_replacing_the_image() {
    if !tools_available() {
        eprintln!("skipped: e2fsprogs is not installed");
        return;
    }
    let tablet = Tablet::new();
    tablet.create();
    tablet.debugfs("sif <2> mode 0100644\n");
    for mode in ["check", "create"] {
        let refused = tablet.run(mode, SIZE, "");
        assert_eq!(refused.status, 82, "{}", refused.stdout);
        assert!(!refused.stdout.contains("RMINSTALLER_STORAGE_KEPT"));
        assert!(!refused.stdout.contains("RMINSTALLER_STORAGE_CREATED"));
        assert_eq!(std::fs::metadata(&tablet.image).unwrap().len(), SIZE);
    }
    // Only the explicit choice removes it, and a new image can then be made.
    let removed = tablet.run("replace", SIZE, "");
    assert_eq!(removed.status, 0);
    assert!(removed.stdout.contains("RMINSTALLER_STORAGE_REMOVED"));
    assert!(!tablet.image.exists());
    assert!(tablet
        .run("replace", SIZE, "")
        .stdout
        .contains("RMINSTALLER_STORAGE_ABSENT"));
    tablet.create();
    assert_eq!(tablet.read_only_check(), 0);
}

#[test]
fn a_check_that_cannot_run_is_never_reported_as_damage() {
    if !tools_available() {
        eprintln!("skipped: e2fsprogs is not installed");
        return;
    }
    let tablet = Tablet::new();
    tablet.create();
    let before = tablet.bytes();
    // The checker itself fails (status 8): nothing is known about the data.
    let failed = tablet.run("check", SIZE, "e2fsck() { return 8; }");
    assert_eq!(failed.status, 86, "{}", failed.stdout);
    assert!(tablet.bytes() == before);
    // A repair that reports success while errors remain is damage.
    let lying = tablet.run(
        "check",
        SIZE,
        "e2fsck() { case \"$1\" in -fp) return 0 ;; *) return 4 ;; esac; }",
    );
    assert_eq!(lying.status, 82, "{}", lying.stdout);
    assert!(lying.stdout.contains("check=4 repair=0 verify=4"));
}

#[test]
fn an_attached_or_unexpected_file_is_refused_before_any_check() {
    if !tools_available() {
        eprintln!("skipped: e2fsprogs is not installed");
        return;
    }
    let tablet = Tablet::new();
    tablet.create();
    tablet.end_session_without_shutdown();
    let before = tablet.bytes();
    // Any call to the checker would be a failure here.
    let no_checker = "e2fsck() { echo CHECKER_RAN; return 0; }";
    for mode in ["check", "create", "replace"] {
        let busy = tablet.run(
            mode,
            SIZE,
            &format!("storage_in_use() {{ return 0; }}\n{no_checker}"),
        );
        assert_eq!(busy.status, 85, "{mode}: {}", busy.stdout);
        assert!(!busy.stdout.contains("CHECKER_RAN"));
    }
    // Wrong size, and permissions other than owner-only, are not reusable.
    for mode in ["check", "create"] {
        assert_eq!(tablet.run(mode, SIZE + 4096, no_checker).status, 81);
    }
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tablet.image, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(tablet.run("check", SIZE, no_checker).status, 81);
        std::fs::set_permissions(&tablet.image, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(
        tablet.bytes() == before,
        "a refused image must not be modified"
    );

    // A path outside the reviewed folder, or an unknown mode, is refused.
    let outside = Tablet::new();
    let script = format!(
        "{ANDROID_STORAGE_FUNCTIONS}\nstorage_base='{}'\nandroid_storage_main \"$@\"\n",
        outside.base.display()
    );
    for arguments in [
        ["replace", "/etc/passwd", "8"],
        ["replace", tablet.image.to_str().unwrap(), "8"],
        ["erase", outside.image.to_str().unwrap(), "8"],
        ["check", outside.image.to_str().unwrap(), "eight"],
    ] {
        let status = Command::new("sh")
            .args(["-c", &script, "rm-installer"])
            .args(arguments)
            .env("PATH", TOOL_PATH)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(87), "{arguments:?}");
    }
    assert!(tablet.image.exists());
}
