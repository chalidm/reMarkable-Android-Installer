# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the actual bounded PIN boot-link cleanup/read-back against temp roots."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

SOURCE = (Path(__file__).resolve().parents[2] / 'core/src/remote.rs').read_text()

def script(name):
    return SOURCE.split(f'const {name}: &str = r#"', 1)[1].split('"#;', 1)[0]

COMPOSE = script('COMPOSE_ROOT_SCRIPT')
CLEANUP = COMPOSE.split('# Stock sync BindsTo=Xochitl:', 1)[1]
CLEANUP = '# Stock sync BindsTo=Xochitl:' + CLEANUP.split('test -f "$mountpoint/etc/systemd/system/xochitl.service.d/', 1)[0]

class PinBootTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='rm-installer-pin-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.links = []
        for prefix in ('etc', 'usr/lib'):
            folder = self.root / prefix / 'systemd/system/multi-user.target.wants'
            folder.mkdir(parents=True)
            link = folder / 'rm-sync.service'
            link.symlink_to('/usr/lib/systemd/system/rm-sync.service')
            self.links.append(link)
        self.sync_unit = self.root / 'usr/lib/systemd/system/rm-sync.service'
        self.sync_unit.write_text('[Unit]\nBindsTo=xochitl.service\n')
        self.stock_unit = self.sync_unit.with_name('xochitl.service')
        self.stock_unit.write_text('[Unit]\nWants=rm-sync.service\n')

    def run_shell(self, text, env=None):
        return subprocess.run(['sh', '-c', 'set -eu; mountpoint="$1";\n' + text,
                               'pin-fixture', str(self.root)], env=env,
                              capture_output=True, text=True, timeout=5)

    def test_cleanup_is_idempotent_and_preserves_stock_sync(self):
        for _ in range(2):
            self.assertEqual(self.run_shell(CLEANUP).returncode, 0)
        self.assertTrue(all(not link.is_symlink() for link in self.links))
        self.assertEqual(self.sync_unit.read_text(), '[Unit]\nBindsTo=xochitl.service\n')
        self.assertEqual(self.stock_unit.read_text(), '[Unit]\nWants=rm-sync.service\n')

    def test_failed_removal_cannot_claim_success(self):
        fake_bin = self.root / 'bin'
        fake_bin.mkdir()
        fake_rm = fake_bin / 'rm'
        fake_rm.write_text('#!/bin/sh\nexit 0\n')
        fake_rm.chmod(0o700)
        env = dict(os.environ, PATH=str(fake_bin) + os.pathsep + os.environ['PATH'])
        self.assertEqual(self.run_shell(CLEANUP, env).returncode, 67)
        self.assertTrue(all(link.is_symlink() for link in self.links))

    def test_unknown_sync_enablement_fails_closed_without_deleting_it(self):
        extra = self.root / 'etc/systemd/system/unexpected.target.wants/rm-sync.service'
        extra.parent.mkdir()
        extra.symlink_to('/usr/lib/systemd/system/rm-sync.service')
        self.assertEqual(self.run_shell(CLEANUP).returncode, 67)
        self.assertTrue(extra.is_symlink())

    def test_both_readbacks_reject_stale_pin_roots_but_allow_legacy(self):
        gate = self.sync_unit.with_name('rm-android-home-unlock.service')
        for name, error in (('VERIFY_COMPOSED_ROOT_SCRIPT', 75),
                            ('VERIFY_INSTALLED_ANDROID_SCRIPT', 121)):
            body = script(name)
            start = body.index('if test -f "$mountpoint/usr/lib/systemd/system/rm-android-home-unlock.service"; then')
            check = body[start:body.index('\nfi', start) + 3]
            self.assertEqual(self.run_shell(check).returncode, 0, name)
            gate.write_text('[Service]\n')
            self.assertEqual(self.run_shell(check).returncode, error, name)
            gate.unlink()
        self.assertEqual(self.run_shell(CLEANUP).returncode, 0)
        gate.write_text('[Service]\n')
        self.assertEqual(self.run_shell(check).returncode, 0)

if __name__ == '__main__':
    unittest.main()
