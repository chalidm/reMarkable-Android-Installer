# SPDX-License-Identifier: GPL-3.0-or-later
"""Execute the shipped cleanup shell, redirected exclusively to temp fixtures."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SOURCE = Path(__file__).resolve().parents[2] / "core/src/remote.rs"
PREFIX = "/home/root/.local/share/remarkable-android"
SCRIPT = SOURCE.read_text().split('const REMOVE_ANDROID_RUNTIME_SCRIPT: &str = r#"')[1].split('"#;')[0]


class CleanupTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="installer-cleanup-test-")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name)
        self.runtime = self.base / "runtime"
        self.runtime.mkdir()
        self.bin = self.base / "bin"
        self.bin.mkdir()
        self.fake_command("sync", "exit 0")
        self.env = dict(os.environ, PATH=str(self.bin) + os.pathsep + os.environ["PATH"])
        self.script = SCRIPT.replace(PREFIX, str(self.runtime)).replace(
            "/sys/block/loop*/loop/backing_file", str(self.base / "loops/loop*/loop/backing_file")
        )

    def fake_command(self, name, body):
        command = self.bin / name
        command.write_text("#!/bin/sh\n" + body + "\n")
        command.chmod(0o700)

    def channel(self, name):
        folder = self.runtime / name
        folder.mkdir()
        for entry in ["redroid-rootfs.squashfs", "remarkable-android-overlay.squashfs",
                      "android-data.ext4", "android-data.ext4.partial", "rollback-old"]:
            (folder / entry).write_text("fixture-" + entry)
        return folder

    def run_cleanup(self, folder, delete=True):
        return subprocess.run(["sh", "-c", self.script, "installer-test", str(folder),
                               "yes" if delete else "no"], env=self.env,
                              capture_output=True, text=True, timeout=5)

    def test_delete_both_models_without_touching_other_channel_or_notes(self):
        for channel in ["android13", "android13-chiappa"]:
            with self.subTest(channel=channel):
                target = self.channel(channel)
                notes = self.base / "notes"
                notes.write_text("keep my notes")
                unrelated = self.runtime / "unrelated"
                unrelated.mkdir(exist_ok=True)
                (unrelated / "android-data.ext4").write_text("keep other data")
                result = self.run_cleanup(target)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("RMINSTALLER_USERDATA_REMOVED", result.stdout)
                self.assertIn("RMINSTALLER_RUNTIME_REMOVED", result.stdout)
                self.assertFalse(target.exists())
                self.assertEqual(notes.read_text(), "keep my notes")
                self.assertEqual((unrelated / "android-data.ext4").read_text(), "keep other data")

    def test_keep_data_and_repeated_delete(self):
        folder = self.channel("android13-chiappa")
        before = (folder / "android-data.ext4").read_bytes()
        result = self.run_cleanup(folder, delete=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("RMINSTALLER_USERDATA_REMOVED", result.stdout)
        self.assertEqual((folder / "android-data.ext4").read_bytes(), before)
        self.assertFalse((folder / "redroid-rootfs.squashfs").exists())
        self.assertEqual(self.run_cleanup(folder).returncode, 0)
        self.assertEqual(self.run_cleanup(folder).returncode, 0)

    def test_noop_rm_cannot_claim_success(self):
        folder = self.channel("android13-chiappa")
        self.fake_command("rm", "exit 0")
        result = self.run_cleanup(folder)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("RMINSTALLER_RUNTIME_REMOVED", result.stdout)
        self.assertTrue((folder / "android-data.ext4").exists())

    def test_failed_userdata_deletion_cannot_claim_success(self):
        folder = self.channel("android13-chiappa")
        self.fake_command("rm", 'case "$*" in *android-data*) exit 1 ;; esac\nexec /bin/rm "$@"')
        result = self.run_cleanup(folder)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("RMINSTALLER_USERDATA_REMOVED", result.stdout)
        self.assertTrue((folder / "android-data.ext4").exists())

    def test_reject_symlink_channel_before_any_removal(self):
        outside = self.base / "notes"
        outside.mkdir()
        secret = outside / "android-data.ext4"
        secret.write_text("preserve")
        folder = self.runtime / "android13-chiappa"
        folder.symlink_to(outside, target_is_directory=True)
        result = self.run_cleanup(folder)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(secret.read_text(), "preserve")

    def test_reject_mounted_userdata_before_any_removal(self):
        folder = self.channel("android13-chiappa")
        backing = self.base / "loops/loop0/loop/backing_file"
        backing.parent.mkdir(parents=True)
        backing.write_text(str(folder / "android-data.ext4") + "\n")
        result = self.run_cleanup(folder)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue((folder / "android-data.ext4").exists())
        self.assertTrue((folder / "redroid-rootfs.squashfs").exists())

    def test_reject_path_traversal(self):
        result = self.run_cleanup(self.runtime / "../notes")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("RMINSTALLER_RUNTIME_REMOVED", result.stdout)


if __name__ == "__main__":
    unittest.main()
