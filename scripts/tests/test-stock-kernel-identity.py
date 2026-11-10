# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the actual stock-kernel identification against every stock boot layout."""
from pathlib import Path
import subprocess
import tempfile
import unittest

SOURCE = (Path(__file__).resolve().parents[2] / 'core/src/remote.rs').read_text()
IDENTITY = SOURCE.split('pub const STOCK_KERNEL_IDENTITY_SCRIPT: &str = r#"', 1)[1].split('"#;', 1)[0]
DEVICE = (Path(__file__).resolve().parents[2] / 'runtime/src/device.rs').read_text()


class StockKernelIdentityTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='rm-installer-stock-kernel-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / 'boot').mkdir()
        (self.root / 'usr/lib/modules').mkdir(parents=True)

    def modules(self, release):
        (self.root / 'usr/lib/modules' / release).mkdir()

    def identify(self, fit_name, declared=''):
        return subprocess.run(
            ['sh', '-c', 'set -eu; mountpoint="$1"; stock_fit_name="$2"; declared_stock_kernel="$3"\n'
             + IDENTITY + 'printf "%s" "$stock_kernel"\n',
             'stock-kernel', str(self.root), fit_name, declared],
            capture_output=True, text=True, timeout=5)

    def assert_kernel(self, fit_name, release, declared=''):
        result = self.identify(fit_name, declared)
        self.assertEqual((result.returncode, result.stdout), (0, release), result.stderr)

    def test_stock_328_links_the_boot_image_to_a_release_named_file(self):
        release = '6.12.49+git-imx8mm-ferrari-g2418a6dae57b'
        (self.root / 'boot' / f'fitImage-{release}').write_bytes(b'fit')
        (self.root / 'boot/fitImage').symlink_to(f'fitImage-{release}')
        self.modules(release)
        self.assert_kernel('fitImage', release)
        self.assert_kernel('fitImage', release, declared=release)

    def test_stock_329_paper_pro_ships_a_plain_boot_image(self):
        release = '6.12.49+git-imx8mm-ferrari-geadc2c7b4701'
        (self.root / 'boot/fitImage').write_bytes(b'fit')
        self.modules(release)
        self.assert_kernel('fitImage', release)
        self.assert_kernel('fitImage', release, declared=release)

    def test_stock_329_move_links_to_a_model_named_file(self):
        release = '6.12.49+git-imx93-chiappa-geadc2c7b4701'
        (self.root / 'boot/fitImage.ahab-imx93-chiappa').write_bytes(b'fit')
        (self.root / 'boot/fitImage.ahab').symlink_to('fitImage.ahab-imx93-chiappa')
        self.modules(release)
        self.assert_kernel('fitImage.ahab', release, declared=release)

    def test_a_different_recorded_kernel_is_refused(self):
        (self.root / 'boot/fitImage').write_bytes(b'fit')
        self.modules('6.12.49+git-imx8mm-ferrari-geadc2c7b4701')
        result = self.identify('fitImage', '6.12.49+git-imx8mm-ferrari-g2418a6dae57b')
        self.assertEqual(result.returncode, 81)

    def test_missing_empty_or_dangling_boot_image_is_refused(self):
        self.modules('6.12.49+git-imx8mm-ferrari-geadc2c7b4701')
        self.assertEqual(self.identify('fitImage').returncode, 81)
        (self.root / 'boot/fitImage').write_bytes(b'')
        self.assertEqual(self.identify('fitImage').returncode, 81)
        (self.root / 'boot/fitImage').unlink()
        (self.root / 'boot/fitImage').symlink_to('fitImage-missing')
        self.assertEqual(self.identify('fitImage').returncode, 81)

    def test_a_boot_link_that_leaves_the_boot_directory_is_refused(self):
        self.modules('6.12.49+git-imx8mm-ferrari-geadc2c7b4701')
        outside = self.root / 'outside'
        outside.write_bytes(b'fit')
        for target in (str(outside), '../outside', 'other-name', 'fitImage-'):
            link = self.root / 'boot/fitImage'
            if link.is_symlink() or link.exists():
                link.unlink()
            link.symlink_to(target)
            self.assertEqual(self.identify('fitImage').returncode, 81, target)
        # A link whose own target is another link is not a plain boot image.
        (self.root / 'boot/fitImage').unlink()
        (self.root / 'boot/fitImage-real').write_bytes(b'fit')
        (self.root / 'boot/fitImage-hop').symlink_to('fitImage-real')
        (self.root / 'boot/fitImage').symlink_to('fitImage-hop')
        self.assertEqual(self.identify('fitImage').returncode, 81)

    def test_zero_two_or_unsafe_module_trees_are_refused(self):
        (self.root / 'boot/fitImage').write_bytes(b'fit')
        self.assertEqual(self.identify('fitImage').returncode, 81)
        self.modules('6.12.49+git-imx8mm-ferrari-geadc2c7b4701')
        self.modules('6.12.49+git+eadc2c7b4701')
        self.assertEqual(self.identify('fitImage').returncode, 81)
        (self.root / 'usr/lib/modules/6.12.49+git+eadc2c7b4701').rmdir()
        (self.root / 'usr/lib/modules/6.12.49+git-imx8mm-ferrari-geadc2c7b4701').rename(
            self.root / 'usr/lib/modules/bad name')
        self.assertEqual(self.identify('fitImage').returncode, 81)
        (self.root / 'usr/lib/modules/bad name').rmdir()
        (self.root / 'elsewhere').mkdir()
        (self.root / 'usr/lib/modules/linked').symlink_to(self.root / 'elsewhere')
        self.assertEqual(self.identify('fitImage').returncode, 81)

    def test_the_stock_return_uses_this_exact_script(self):
        self.assertIn('stage=stock-kernel\n{stock_kernel_identity}\n', DEVICE)
        self.assertIn('rm_android_installer_core::remote::STOCK_KERNEL_IDENTITY_SCRIPT', DEVICE)
        self.assertNotIn('stock_fit_prefix', DEVICE)


if __name__ == '__main__':
    unittest.main()
