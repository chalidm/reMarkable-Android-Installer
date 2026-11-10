#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
"""Release executables must not embed the builder's paths."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / "scripts/rust-path-remap.sh"
VERIFIER = ROOT / "scripts/verify-no-build-paths.py"
SEPARATOR = "\x1f"


def remap_flags(environment, root):
    script = f'source "{HELPER}"; rm_remap_rust_paths "$1"; printf %s "$CARGO_ENCODED_RUSTFLAGS"'
    base = {"PATH": os.environ["PATH"]}
    base.update(environment)
    done = subprocess.run(["bash", "-c", script, "bash", root], env=base,
                          capture_output=True, text=True, timeout=30)
    assert done.returncode == 0, done.stderr
    return done.stdout.split(SEPARATOR)


class HelperTests(unittest.TestCase):
    def test_mappings_run_from_the_broadest_prefix_to_the_most_specific(self):
        flags = remap_flags({"HOME": "/home/tester", "CARGO_HOME": "/home/tester/.cargo",
                             "RUSTUP_HOME": "/opt/rustup"}, "/work/installer")
        self.assertEqual(flags, [
            "--remap-path-prefix=/home/tester=/builder",
            "--remap-path-prefix=/opt/rustup=/rustup",
            "--remap-path-prefix=/home/tester/.cargo=/cargo",
            "--remap-path-prefix=/work/installer=/src/installer",
        ])

    def test_defaults_follow_the_home_directory_and_existing_flags_are_kept(self):
        flags = remap_flags({"HOME": "/home/tester", "RUSTFLAGS": "-C target-feature=+crt-static"},
                            "/work/installer")
        self.assertEqual(flags[:2], ["-C", "target-feature=+crt-static"])
        self.assertIn("--remap-path-prefix=/home/tester/.cargo=/cargo", flags)
        self.assertIn("--remap-path-prefix=/home/tester/.rustup=/rustup", flags)
        encoded = remap_flags({"HOME": "/home/tester", "CARGO_ENCODED_RUSTFLAGS": "-Cdebuginfo=0"},
                              "/work/installer")
        self.assertEqual(encoded[0], "-Cdebuginfo=0")

    def test_paths_with_spaces_and_a_target_directory_survive(self):
        flags = remap_flags({"HOME": "/home/test user", "CARGO_TARGET_DIR": "/var/cache/target dir"},
                            "/work/my installer")
        self.assertIn("--remap-path-prefix=/home/test user=/builder", flags)
        self.assertIn("--remap-path-prefix=/var/cache/target dir=/target", flags)
        self.assertEqual(flags[-1], "--remap-path-prefix=/work/my installer=/src/installer")

    def test_a_root_home_directory_is_not_remapped(self):
        flags = remap_flags({"HOME": "/", "CARGO_HOME": "/cargo-home", "RUSTUP_HOME": "/rustup-home"},
                            "/work/installer")
        self.assertNotIn("--remap-path-prefix=/=/builder", flags)

    def test_every_release_build_script_applies_the_remap_and_the_check(self):
        scripts = ["build-linux-installer.sh", "build-macos-installer.sh"]
        if (ROOT / "scripts/build-windows-cross.sh").exists():
            scripts.append("build-windows-cross.sh")
        for name in scripts:
            text = (ROOT / "scripts" / name).read_text()
            self.assertIn('source "$root/scripts/rust-path-remap.sh"', text, name)
            self.assertIn('rm_remap_rust_paths "$root"', text, name)
            compile_at = min(index for index in (text.find("cargo tauri build"), text.find("cargo xwin build"))
                             if index >= 0)
            self.assertLess(text.index('rm_remap_rust_paths "$root"'), compile_at, name)
            self.assertIn("verify-no-build-paths.py", text, name)
        windows = (ROOT / "scripts/build-windows-portable.ps1").read_text()
        self.assertIn("CARGO_ENCODED_RUSTFLAGS", windows)
        self.assertLess(windows.index("CARGO_ENCODED_RUSTFLAGS"), windows.index("& cargo tauri build"))
        self.assertIn("embeds a local build path", windows)
        helper = (ROOT / "scripts/build-tablet-awake-helper.sh").read_text()
        self.assertIn("-ffile-prefix-map=", helper)


@unittest.skipUnless(shutil.which("cargo"), "needs cargo")
class RustBuildTests(unittest.TestCase):
    """A path dependency outside the app's workspace is compiled with absolute paths."""

    def build(self, remapped):
        directory = tempfile.TemporaryDirectory(prefix="rm-remap-checkout-")
        self.addCleanup(directory.cleanup)
        root = Path(directory.name).resolve()
        (root / "lib/src").mkdir(parents=True)
        (root / "app/src").mkdir(parents=True)
        (root / "lib/Cargo.toml").write_text(
            '[package]\nname = "lib"\nversion = "0.1.0"\nedition = "2021"\n')
        (root / "lib/src/lib.rs").write_text(textwrap.dedent("""\
            pub fn place(n: u32) -> &'static str {
                if n > 1_000_000 { panic!("unreachable in the test") }
                file!()
            }
            """))
        (root / "app/Cargo.toml").write_text(textwrap.dedent("""\
            [package]
            name = "app"
            version = "0.1.0"
            edition = "2021"

            [workspace]

            [dependencies]
            lib = { path = "../lib" }
            """))
        (root / "app/src/main.rs").write_text(
            'fn main() { println!("{}", lib::place(std::env::args().count() as u32)); }\n')
        environment = {key: value for key, value in os.environ.items()
                       if key not in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_TARGET_DIR")}
        environment["CARGO_TARGET_DIR"] = str(root / "target")
        if remapped:
            script = f'source "{HELPER}"; rm_remap_rust_paths "$1"; exec cargo build --release --offline -q'
            command = ["bash", "-c", script, "bash", str(root)]
        else:
            command = ["cargo", "build", "--release", "--offline", "-q"]
        done = subprocess.run(command, cwd=root / "app", env=environment,
                              capture_output=True, text=True, timeout=300)
        self.assertEqual(done.returncode, 0, done.stderr)
        return root, root / "target/release/app"

    def test_the_checkout_path_is_in_the_binary_without_the_remap_and_gone_with_it(self):
        root, binary = self.build(remapped=False)
        self.assertIn(str(root).encode(), binary.read_bytes())
        check = subprocess.run(["python3", str(VERIFIER), "--root", str(root), str(binary)],
                               capture_output=True, text=True)
        self.assertEqual(check.returncode, 1, check.stdout + check.stderr)

        root, binary = self.build(remapped=True)
        self.assertNotIn(str(root).encode(), binary.read_bytes())
        self.assertIn(b"/src/installer/lib/src/lib.rs", binary.read_bytes())
        check = subprocess.run(["python3", str(VERIFIER), "--root", str(root), str(binary)],
                               capture_output=True, text=True)
        self.assertEqual(check.returncode, 0, check.stdout + check.stderr)


class VerifierTests(unittest.TestCase):
    def test_utf16_paths_are_found_too(self):
        with tempfile.TemporaryDirectory(prefix="rm-remap-verifier-") as directory:
            root = Path(directory) / "workspace-checkout"
            root.mkdir()
            artifact = Path(directory) / "binary.exe"
            artifact.write_bytes(b"MZ" + str(root).encode("utf-16-le") + b"\0\0")
            check = subprocess.run(["python3", str(VERIFIER), "--root", str(root), str(artifact)],
                                   capture_output=True, text=True)
            self.assertEqual(check.returncode, 1, check.stdout)
            artifact.write_bytes(b"MZ clean")
            check = subprocess.run(["python3", str(VERIFIER), "--root", str(root), str(artifact)],
                                   capture_output=True, text=True)
            self.assertEqual(check.returncode, 0, check.stderr)


if __name__ == "__main__":
    unittest.main()
