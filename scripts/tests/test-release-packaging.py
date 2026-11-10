#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
"""Release-contract regression checks; no network, native build or tablet access."""
import json
from pathlib import Path
import re
import shlex
import unittest

ROOT = Path(__file__).resolve().parents[2]


class ReleasePackagingTests(unittest.TestCase):
    def test_smoke_commands_match_the_example_distribution(self):
        config = json.loads((ROOT / "config/installer-build.example.json").read_text())
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        commands = re.findall(r"^\s+(\./scripts/build-(?:linux|macos)-installer\.sh[^\n]*)$", workflow, re.M)
        self.assertEqual(len(commands), 2)
        for command in commands:
            with self.subTest(command=command):
                args = shlex.split(command)
                self.assertIn("--smoke", args)
                self.assertEqual("--test" in args, config["distribution_mode"] == "test")

    def test_both_active_lockfiles_use_patched_tls(self):
        for relative in ("Cargo.lock", "src-tauri/Cargo.lock"):
            blocks = (ROOT / relative).read_text().split("[[package]]")
            packages = [b for b in blocks if re.search(r'^name = "rustls"$', b, re.M)]
            self.assertEqual(len(packages), 1, relative)
            version = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)"$', packages[0], re.M)
            self.assertIsNotNone(version, relative)
            self.assertGreaterEqual(tuple(map(int, version.groups())), (0, 23, 45), relative)

    def test_windows_notices_are_required_before_the_executable_is_built(self):
        script = (ROOT / "scripts/build-windows-portable.ps1").read_text()
        stage = 'package-windows-notices.ps1") -OutputDirectory $PortableDirectory'
        self.assertIn(stage, script)
        self.assertLess(script.index(stage), script.index("& cargo tauri build"))
        self.assertIn("Distribute the complete directory", script)

    def test_notice_packaging_is_exercised_by_windows_ci(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("run: ./scripts/tests/test-windows-notices.ps1", workflow)
        self.assertIn("../scripts/package-windows-notices.ps1 -OutputDirectory", workflow)
        self.assertIn('cargo install cargo-about --version "=0.8.4" --locked', workflow)

    def test_required_document_sources_exist(self):
        for relative in ("LICENSE", "THIRD_PARTY-NOTICES.md", "SECURITY.md", "PRIVACY.md",
                         "USAGE_COUNTS.md", "docs/USING_THE_INSTALLER.md"):
            self.assertTrue((ROOT / relative).is_file(), relative)
            self.assertGreater((ROOT / relative).stat().st_size, 0, relative)


if __name__ == "__main__":
    unittest.main()
