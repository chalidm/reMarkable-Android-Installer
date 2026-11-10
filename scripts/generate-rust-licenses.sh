#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
set -euo pipefail

workspace_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
output="${1:?usage: generate-rust-licenses.sh OUTPUT.html [TARGET ...]}"
shift
targets=("$@")
if (( ${#targets[@]} == 0 )); then
    targets=(x86_64-pc-windows-msvc)
fi
command -v cargo-about >/dev/null 2>&1 || {
    echo 'cargo-about 0.8.4 is required (cargo install --locked --version =0.8.4 cargo-about).' >&2
    exit 2
}
[[ "$(cargo about --version)" == 'cargo-about 0.8.4' ]] || {
    echo "Expected cargo-about 0.8.4, found $(cargo about --version)." >&2
    exit 2
}
mkdir -p "$(dirname "$output")"
partial="${output}.partial"
rm -f "$partial"
target_arguments=()
for target in "${targets[@]}"; do
    [[ "$target" =~ ^[A-Za-z0-9_.-]+$ ]] || {
        echo "Invalid Rust target triple: $target" >&2
        exit 2
    }
    target_arguments+=(--target "$target")
done
cargo about generate \
    --manifest-path "$workspace_root/src-tauri/Cargo.toml" \
    --config "$workspace_root/about.toml" \
    "${target_arguments[@]}" \
    --locked --fail \
    --output-file "$partial" \
    "$workspace_root/about.hbs"
test -s "$partial"
grep -Fq 'Rust third-party licences' "$partial"
mv "$partial" "$output"
