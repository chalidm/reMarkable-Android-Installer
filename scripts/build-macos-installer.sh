#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
smoke=0
test_mode=0
build_config="${RM_INSTALLER_BUILD_CONFIG:-}"
while (($#)); do
    case "$1" in
        --smoke) smoke=1 ;;
        --test) test_mode=1 ;;
        --build-config) build_config="${2:?}"; shift ;;
        *) echo 'usage: build-macos-installer.sh [--smoke] [--test] --build-config BUILD.json' >&2; exit 2 ;;
    esac
    shift
done
[[ "$(uname -s)" == Darwin ]] || { echo 'This bundle must be built on macOS.' >&2; exit 2; }

[[ -f "$build_config" ]] || { echo 'A build configuration is required.' >&2; exit 2; }
build_config="$(realpath "$build_config")"
distribution_mode="$(python3 - "$build_config" distribution_mode <<'PY'
import json, pathlib, sys
print(json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")).get(sys.argv[2], ""))
PY
)"
catalog_url="$(python3 - "$build_config" release_index_url <<'PY'
import json, pathlib, sys
print(json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")).get(sys.argv[2], ""))
PY
)"
if ((test_mode)); then
    [[ "$distribution_mode" == test ]] || { echo 'The build configuration is not a test configuration.' >&2; exit 2; }
else
    [[ "$distribution_mode" == production ]] || { echo 'The build configuration is not a production configuration.' >&2; exit 2; }
fi
[[ "$catalog_url" == https://*/releases.json && "$catalog_url" != *'?'* &&
   "$catalog_url" != *'#'* && "$catalog_url" != *'@'* ]] || {
    echo 'The build configuration must contain a credential-free HTTPS catalog URL ending in /releases.json.' >&2
    exit 2
}
catalog_host="${catalog_url#https://}"
catalog_host="${catalog_host%%/*}"
if (( smoke == 0 )) && [[ "$catalog_host" == *.invalid ]]; then
    echo 'A public bundle may not use a placeholder release catalog.' >&2
    exit 2
fi

for command in cargo cargo-about codesign hdiutil lipo python3 realpath rustup shasum xcrun; do
    command -v "$command" >/dev/null 2>&1 || { echo "$command is required." >&2; exit 2; }
done
[[ "$(cargo about --version)" == 'cargo-about 0.8.4' ]] || {
    echo 'cargo-about 0.8.4 is required.' >&2
    exit 2
}
[[ "$(cargo tauri --version)" == 'tauri-cli 2.11.4' ]] || {
    echo 'tauri-cli 2.11.4 is required.' >&2
    exit 2
}
for target in x86_64-apple-darwin aarch64-apple-darwin; do
    rustup target list --installed | grep -Fxq "$target" || {
        echo "Rust target $target is required." >&2
        exit 2
    }
done

if (( smoke == 1 )); then
    export APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
else
    [[ -n "${APPLE_SIGNING_IDENTITY:-}" || -n "${APPLE_CERTIFICATE:-}" ]] || {
        echo 'A public macOS bundle requires an Apple Developer ID signing identity.' >&2
        exit 2
    }
    if [[ -n "${APPLE_ID:-}" ]]; then
        [[ -n "${APPLE_PASSWORD:-}" && -n "${APPLE_TEAM_ID:-}" ]] || {
            echo 'APPLE_PASSWORD and APPLE_TEAM_ID are required with APPLE_ID.' >&2
            exit 2
        }
    elif [[ -n "${APPLE_API_KEY:-}" ]]; then
        [[ -n "${APPLE_API_ISSUER:-}" ]] || {
            echo 'APPLE_API_ISSUER is required with APPLE_API_KEY.' >&2
            exit 2
        }
    else
        echo 'A public macOS bundle requires Apple notarization credentials.' >&2
        exit 2
    fi
fi

build_commit="$(git -C "$root" rev-parse --verify HEAD)"
[[ "$build_commit" =~ ^[0-9a-f]{40}$ ]] || { echo 'Could not resolve the installer commit.' >&2; exit 2; }
[[ -z "$(git -C "$root" status --porcelain=v1 --untracked-files=all)" ]] || {
    echo 'Refusing to package a dirty installer worktree.' >&2
    exit 2
}

licenses="$root/RUST-THIRD-PARTY-LICENSES.html"
cleanup() { rm -f "$licenses"; }
trap cleanup EXIT
"$root/scripts/generate-rust-licenses.sh" "$licenses" \
    x86_64-apple-darwin aarch64-apple-darwin

# Keep the builder's home, cargo registry and checkout paths out of the executable.
# shellcheck disable=SC1091
source "$root/scripts/rust-path-remap.sh"
rm_remap_rust_paths "$root"

bundle_root="$root/src-tauri/target/universal-apple-darwin/release/bundle"
rm -rf "$bundle_root/macos" "$bundle_root/dmg"
bundle_config='{"bundle":{"resources":{"../THIRD_PARTY-NOTICES.md":"THIRD_PARTY-NOTICES.md","../SECURITY.md":"SECURITY.md","../PRIVACY.md":"PRIVACY.md","../docs/USING_THE_INSTALLER.md":"USING_THE_INSTALLER.md","../RUST-THIRD-PARTY-LICENSES.html":"RUST-THIRD-PARTY-LICENSES.html"}}}'
(
    cd "$root/src-tauri"
    RM_INSTALLER_BUILD_ID="$build_commit" \
    RM_INSTALLER_BUILD_CONFIG="$build_config" \
    cargo tauri build --target universal-apple-darwin --bundles app,dmg \
        --config "$bundle_config" -- --locked
)

app_count="$(find "$bundle_root/macos" -mindepth 1 -maxdepth 1 -type d -name '*.app' | wc -l | tr -d ' ')"
dmg_count="$(find "$bundle_root/dmg" -mindepth 1 -maxdepth 1 -type f -name '*.dmg' | wc -l | tr -d ' ')"
[[ "$app_count" == 1 ]] || {
    echo 'Expected exactly one macOS application bundle.' >&2
    exit 1
}
[[ "$dmg_count" == 1 ]] || {
    echo 'Expected exactly one macOS disk image.' >&2
    exit 1
}
app="$(find "$bundle_root/macos" -mindepth 1 -maxdepth 1 -type d -name '*.app' -print -quit)"
dmg="$(find "$bundle_root/dmg" -mindepth 1 -maxdepth 1 -type f -name '*.dmg' -print -quit)"
executable_count="$(find "$app/Contents/MacOS" -maxdepth 1 -type f -perm -111 | wc -l | tr -d ' ')"
[[ "$executable_count" == 1 ]] || { echo 'Expected exactly one executable in the app bundle.' >&2; exit 1; }
executable="$(find "$app/Contents/MacOS" -maxdepth 1 -type f -perm -111 -print -quit)"
codesign --verify --deep --strict --verbose=2 "$app"
lipo "$executable" -verify_arch x86_64 arm64
hdiutil verify "$dmg" >/dev/null
LC_ALL=C grep -aFq "$catalog_url" "$executable" || {
    echo 'The macOS executable does not contain the selected release catalog URL.' >&2
    exit 1
}
LC_ALL=C grep -aFq "$build_commit" "$executable" || {
    echo 'The macOS executable does not contain its exact source identity.' >&2
    exit 1
}
python3 "$root/scripts/verify-no-build-paths.py" --root "$root" "$executable"
for resource in THIRD_PARTY-NOTICES.md SECURITY.md PRIVACY.md \
        USING_THE_INSTALLER.md RUST-THIRD-PARTY-LICENSES.html; do
    [[ -f "$app/Contents/Resources/$resource" ]] || {
        echo "The macOS application omits $resource." >&2
        exit 1
    }
done
if (( smoke == 0 )); then
    xcrun stapler validate "$dmg"
fi

dmg_name="$(basename "$dmg")"
dmg_digest="$(shasum -a 256 "$dmg" | cut -d ' ' -f 1)"
printf '%s  %s\n' "$dmg_digest" "$dmg_name" >"$dmg.sha256"
(cd "$(dirname "$dmg")" && shasum -a 256 -c "$dmg_name.sha256")

echo "Verified $distribution_mode universal macOS bundle: $dmg"
