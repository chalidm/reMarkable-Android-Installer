#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
compiler="${AARCH64_CC:-aarch64-linux-gnu-gcc}"
source_file="$root/runtime/helpers/tablet_awake.c"
output="$root/runtime/assets/rm-installer-tablet-awake-aarch64"

command -v "$compiler" >/dev/null 2>&1 || {
    echo "Missing aarch64 compiler: $compiler" >&2
    exit 1
}
mkdir -p "$(dirname "$output")"
SOURCE_DATE_EPOCH=0 "$compiler" \
    -ffile-prefix-map="$root=/src/installer" \
    -Os -static -nostdlib -ffreestanding -fno-builtin -fno-stack-protector \
    -fno-ident -Wall -Wextra -Werror \
    -Wl,--build-id=none -Wl,-z,noexecstack -Wl,--strip-all \
    "$source_file" -o "$output"
chmod 0644 "$output"

file "$output"
sha256sum "$output"
