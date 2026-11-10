#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Execute the actual stock-preparation shell in an isolated fake tablet.

All absolute tablet paths are redirected into TemporaryDirectory. Service and
D-Bus commands are mocks; the tests never contact or change a physical tablet.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / 'core/src/remote.rs').read_text()
SCRIPT = SOURCE.split('const PREPARE_STOCK_SCRIPT: &str = r#"', 1)[1].split('"#;', 1)[0]
UNITS = ['update-engine.service', 'swupdate.service', 'swupdate.socket', 'rm-apply-ota.service']
MOCK = r'''
import json, os
from pathlib import Path
import sys
root = Path(os.environ['RM_PREPARE_FIXTURE'])
state = json.loads((root/'state.json').read_text())
command = Path(sys.argv[0]).name
args = sys.argv[1:]
state['calls'].append([command] + args)
code, output = 0, ''
def masked(unit): return (root/'run/systemd/system'/unit).is_symlink()
def mask(unit):
    path = root/'run/systemd/system'/unit
    if not path.is_symlink(): path.symlink_to('/dev/null')
if command == 'systemctl':
    units = [a for a in args if a.endswith(('.service', '.socket'))]
    if 'unmask' in args:
        for unit in units:
            path = root/'run/systemd/system'/unit
            if path.is_symlink(): path.unlink()
    elif 'mask' in args:
        for unit in units: mask(unit)
    elif 'restart' in args or 'start' in args:
        for unit in units:
            # Stock 3.28: update-engine.service Requires=swupdate.service.
            if masked(unit) or (unit == 'update-engine.service' and masked('swupdate.service')):
                code = 1
                state['dependency_refusal'] = True
            else:
                state['active'][unit] = 'active'
                if unit == 'update-engine.service': state['active']['swupdate.service'] = 'active'
    elif 'stop' in args:
        for unit in units: state['active'][unit] = 'inactive'
    elif 'show' in args:
        output = state['active'].get(units[0], 'inactive')
    elif 'is-active' in args:
        code = 0 if state['active'].get(units[0]) == 'active' else 3
    else:
        code = 90
elif command == 'busctl':
    if state.get('bus_failure') or state['active'].get('update-engine.service') != 'active':
        code = 1
    elif args[-1] == 'GetStatus':
        output = 's "' + state.get('vendor_status', 'UPDATE_STATUS_IDLE') + '"'
    elif args[-1] != 'ResetStatus':
        code = 90
elif command != 'sync':
    code = 90
(root/'state.json').write_text(json.dumps(state))
if output: print(output)
sys.exit(code)
'''

class PreparationTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='rm-prepare-fixture-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        for directory in ['home/root/.config/remarkable', 'run/systemd/system', 'sys/class/block/mmcblk0/device', 'lpgpr', 'bin']:
            (self.root/directory).mkdir(parents=True, exist_ok=True)
        (self.root/'home/root/.config/remarkable/xochitl.conf').write_text('[General]\nAutoUpdate=true\nUnrelatedSetting=private-untouched\n')
        for name, value in [('root_part', 'a'), ('swu_status', '0'), ('swu_applied', '0')]:
            (self.root/'lpgpr'/name).write_text(value+'\n')
        (self.root/'sys/class/block/mmcblk0/device/boot_part').write_text('1\n')
        self.state = {'calls': [], 'active': {'xochitl.service': 'active', 'update-engine.service': 'active', 'swupdate.service': 'active'}}
        for command in ['systemctl', 'busctl', 'sync']:
            target = self.root/'bin'/command
            target.write_text('#!'+sys.executable+'\n'+MOCK)
            target.chmod(0o700)

    def run_prepare(self):
        (self.root/'state.json').write_text(json.dumps(self.state))
        script = SCRIPT
        for path in ['/home/root', '/run/systemd/system', '/sys/class/block']:
            script = script.replace(path, str(self.root)+path)
        result = subprocess.run(['sh', '-c', script, 'test', str(self.root/'lpgpr/root_part'), '/dev/mmcblk0', 'a'],
            env={**os.environ, 'PATH': str(self.root/'bin')+':'+os.environ['PATH'], 'RM_PREPARE_FIXTURE': str(self.root)},
            text=True, capture_output=True, timeout=10)
        self.state = json.loads((self.root/'state.json').read_text())
        return result

    def mask(self, units=UNITS):
        for unit in units:
            (self.root/'run/systemd/system'/unit).symlink_to('/dev/null')
            self.state['active'][unit] = 'inactive'

    def assert_prepared(self, result):
        self.assertEqual(result.returncode, 0, result.stdout+result.stderr)
        self.assertIn('RMPREPARE_STOCK_READY', result.stdout)
        self.assertNotIn('private-untouched', result.stdout+result.stderr)
        self.assertEqual(self.state['active']['xochitl.service'], 'active')
        for unit in UNITS:
            self.assertEqual(os.readlink(self.root/'run/systemd/system'/unit), '/dev/null')
            self.assertNotEqual(self.state['active'].get(unit), 'active')
        self.assertEqual((self.root/'lpgpr/root_part').read_text(), 'a\n')
        self.assertEqual((self.root/'sys/class/block/mmcblk0/device/boot_part').read_text(), '1\n')

    def test_prepared_idle_tablet_never_unmasks_or_restarts_updater(self):
        self.mask()
        self.state['active']['swupdate.service'] = 'failed'
        self.assert_prepared(self.run_prepare())
        self.assertFalse(self.state.get('dependency_refusal'))
        for call in self.state['calls']:
            self.assertNotIn('unmask', call)
            self.assertNotIn('restart', call)
            self.assertNotEqual(call[0], 'busctl')

    def test_fresh_then_repeated_preparation_is_idempotent(self):
        self.assert_prepared(self.run_prepare())
        self.state['calls'] = []
        self.assert_prepared(self.run_prepare())
        self.assertFalse(any('restart' in c or 'unmask' in c for c in self.state['calls']))

    def test_partial_idle_masks_are_completed_without_reopening_updater(self):
        self.mask(['swupdate.service'])
        self.state['active']['update-engine.service'] = 'inactive'
        self.assert_prepared(self.run_prepare())
        self.assertFalse(any('restart' in c or 'unmask' in c for c in self.state['calls']))

    def test_unsafe_ota_state_fails_before_changing_config_or_services(self):
        for value in ['2', '3', '7']:
            (self.root/'lpgpr/swu_status').write_text(value+'\n')
            result = self.run_prepare()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('RMPREPARE_STOCK_STAGE=boot_state', result.stdout)
            self.assertEqual(self.state['calls'], [])
            self.assertIn('AutoUpdate=true', (self.root/'home/root/.config/remarkable/xochitl.conf').read_text())

    def test_known_pending_reboot_state_uses_vendor_reset_and_clears_only_one(self):
        (self.root/'lpgpr/swu_status').write_text('1\n')
        self.assert_prepared(self.run_prepare())
        self.assertEqual((self.root/'lpgpr/swu_status').read_text(), '0\n')
        self.assertTrue(any(c[0] == 'busctl' and c[-1] == 'ResetStatus' for c in self.state['calls']))

    def test_applied_update_cannot_be_prepared(self):
        (self.root/'lpgpr/swu_applied').write_text('1\n')
        result = self.run_prepare()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.state['calls'], [])

    def test_failed_dbus_reset_names_stage_and_restores_stock_ui(self):
        self.state['bus_failure'] = True
        result = self.run_prepare()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('RMPREPARE_STOCK_STAGE=reset_update_manager', result.stdout)
        self.assertNotIn('RMPREPARE_STOCK_READY', result.stdout)
        self.assertEqual(self.state['active']['xochitl.service'], 'active')
        self.assertTrue((self.root/'run/systemd/system/update-engine.service').is_symlink())

    def test_blocked_but_active_updater_is_not_assumed_idle(self):
        self.mask(['update-engine.service'])
        result = self.run_prepare()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('RMPREPARE_STOCK_STAGE=reuse_idle_updater', result.stdout)
        self.assertFalse(any('restart' in c or 'unmask' in c for c in self.state['calls']))

if __name__ == '__main__':
    unittest.main(verbosity=2)
