#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
"""Fail when a release executable still carries the builder's local paths.

The release scripts remap Rust paths while compiling (rust-path-remap.sh).
This is the matching check on the finished artifact: it looks for the builder's
home directory, the checkout, the cargo and rustup homes and the user's
/home/<name>/ or /Users/<name>/ directory, as ASCII and as UTF-16.
"""
import argparse
import getpass
import os
from pathlib import Path
import sys


def needles(root):
    candidates = {str(root)}
    home = os.environ.get("HOME") or str(Path.home())
    candidates.add(home)
    for variable in ("CARGO_HOME", "RUSTUP_HOME", "CARGO_TARGET_DIR"):
        if os.environ.get(variable):
            candidates.add(os.environ[variable])
    candidates.add(str(Path(home) / ".cargo"))
    candidates.add(str(Path(home) / ".rustup"))
    try:
        user = getpass.getuser()
    except Exception:  # noqa: BLE001 - a missing account name only narrows the check
        user = ""
    if user and user != "root":
        candidates.update({f"/home/{user}/", f"/Users/{user}/"})
    # "/" and other very short values would match ordinary strings.
    return sorted(value for value in candidates if len(value.rstrip("/")) >= 5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path,
                        help="the checkout the artifact was built from")
    parser.add_argument("artifact", nargs="+", type=Path)
    arguments = parser.parse_args()

    patterns = []
    for value in needles(arguments.root.resolve()):
        patterns.append((value, value.encode("utf-8")))
        patterns.append((value, value.encode("utf-16-le")))

    failed = False
    for artifact in arguments.artifact:
        data = artifact.read_bytes()
        for value, pattern in patterns:
            count = data.count(pattern)
            if count:
                failed = True
                print(f"{artifact}: {count} occurrence(s) of the build path {value!r}",
                      file=sys.stderr)
    if failed:
        print("The artifact embeds local build paths; check rust-path-remap.sh.", file=sys.stderr)
        return 1
    print("No local build paths found in: " + ", ".join(str(item) for item in arguments.artifact))
    return 0


if __name__ == "__main__":
    sys.exit(main())
