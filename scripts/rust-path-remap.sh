#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
#
# Source this from a release build script, then call:
#
#     rm_remap_rust_paths "$root"
#
# It adds --remap-path-prefix options to cargo's rustc flags so the executables
# carry neither the builder's home directory, cargo registry and toolchain
# locations nor the checkout path in panic locations, file!() strings and debug
# information. rustc uses the LAST mapping that matches a path, so the options
# run from the broadest prefix to the most specific one. The flags travel in
# CARGO_ENCODED_RUSTFLAGS, which tolerates spaces in paths and takes precedence
# over RUSTFLAGS, so flags the caller already set in either variable are kept.

rm_remap_rust_paths() {
    local root="${1:?rm_remap_rust_paths needs the workspace root}"
    local home="${HOME:-}"
    local cargo_home="${CARGO_HOME:-$home/.cargo}"
    local rustup_home="${RUSTUP_HOME:-$home/.rustup}"
    local separator=$'\x1f' flags='' word mapping
    local -a words=() mappings=()

    if [[ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
        flags="${CARGO_ENCODED_RUSTFLAGS}${separator}"
    elif [[ -n "${RUSTFLAGS:-}" ]]; then
        read -r -a words <<<"$RUSTFLAGS"
        for word in "${words[@]}"; do
            flags+="${word}${separator}"
        done
    fi

    # A home directory of "/" would remap every absolute path.
    [[ ${#home} -gt 1 ]] && mappings+=("$home=/builder")
    mappings+=("$rustup_home=/rustup" "$cargo_home=/cargo")
    [[ -z "${CARGO_TARGET_DIR:-}" ]] || mappings+=("$CARGO_TARGET_DIR=/target")
    mappings+=("$root=/src/installer")

    for mapping in "${mappings[@]}"; do
        flags+="--remap-path-prefix=${mapping}${separator}"
    done
    export CARGO_ENCODED_RUSTFLAGS="${flags%"$separator"}"
}
