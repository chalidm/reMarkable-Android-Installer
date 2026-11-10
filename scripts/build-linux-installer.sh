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
        *) echo 'usage: build-linux-installer.sh [--smoke] [--test] --build-config BUILD.json' >&2; exit 2 ;;
    esac
    shift
done
[[ "$(uname -s)" == Linux ]] || { echo 'This bundle must be built on Linux.' >&2; exit 2; }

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

for command in cargo cargo-about dpkg-deb python3 realpath sha256sum; do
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

build_commit="$(git -C "$root" rev-parse --verify HEAD)"
[[ "$build_commit" =~ ^[0-9a-f]{40}$ ]] || { echo 'Could not resolve the installer commit.' >&2; exit 2; }
[[ -z "$(git -C "$root" status --porcelain=v1 --untracked-files=all)" ]] || {
    echo 'Refusing to package a dirty installer worktree.' >&2
    exit 2
}

licenses="$root/RUST-THIRD-PARTY-LICENSES.html"
temporary=''
cleanup() {
    rm -f "$licenses"
    [[ -z "$temporary" ]] || rm -rf -- "$temporary"
}
trap cleanup EXIT
"$root/scripts/generate-rust-licenses.sh" "$licenses" x86_64-unknown-linux-gnu

# Keep the builder's home, cargo registry and checkout paths out of the executable.
# shellcheck disable=SC1091
source "$root/scripts/rust-path-remap.sh"
rm_remap_rust_paths "$root"

bundle_root="$root/src-tauri/target/release/bundle"
rm -rf "$bundle_root/deb" "$bundle_root/appimage"
bundle_config='{"bundle":{"resources":{"../THIRD_PARTY-NOTICES.md":"THIRD_PARTY-NOTICES.md","../SECURITY.md":"SECURITY.md","../PRIVACY.md":"PRIVACY.md","../docs/USING_THE_INSTALLER.md":"USING_THE_INSTALLER.md","../RUST-THIRD-PARTY-LICENSES.html":"RUST-THIRD-PARTY-LICENSES.html"}}}'
(
    cd "$root/src-tauri"
    RM_INSTALLER_BUILD_ID="$build_commit" \
    RM_INSTALLER_BUILD_CONFIG="$build_config" \
    cargo tauri build --bundles deb,appimage --config "$bundle_config" -- --locked
)

mapfile -d '' debs < <(find "$bundle_root/deb" -maxdepth 1 -type f -name '*.deb' -print0)
mapfile -d '' appimages < <(find "$bundle_root/appimage" -maxdepth 1 -type f -name '*.AppImage' -print0)
(( ${#debs[@]} == 1 )) || { echo 'Expected exactly one Debian package.' >&2; exit 1; }
(( ${#appimages[@]} == 1 )) || { echo 'Expected exactly one AppImage.' >&2; exit 1; }
# Normalize distribution filenames before checksums/signatures are generated.
# Tauri's product display name may contain spaces; download names must not.
for bundle_array in debs appimages; do
    declare -n bundles="$bundle_array"
    bundle="${bundles[0]}"
    normalized="$(dirname "$bundle")/$(basename "$bundle" | tr ' ' '-')"
    if [[ "$bundle" != "$normalized" ]]; then
        [[ ! -e "$normalized" ]] || { echo 'Normalized bundle already exists.' >&2; exit 1; }
        mv -- "$bundle" "$normalized"
        bundles[0]="$normalized"
    fi
done
unset -n bundles
dpkg-deb --info "${debs[0]}" >/dev/null
[[ -x "${appimages[0]}" ]] || { echo 'The AppImage is not executable.' >&2; exit 1; }
executable="$root/src-tauri/target/release/rm-android-installer"
LC_ALL=C grep -aFq "$catalog_url" "$executable" || {
    echo 'The Linux executable does not contain the selected release catalog URL.' >&2
    exit 1
}
LC_ALL=C grep -aFq "$build_commit" "$executable" || {
    echo 'The Linux executable does not contain its exact source identity.' >&2
    exit 1
}
python3 "$root/scripts/verify-no-build-paths.py" --root "$root" "$executable"

deb_contents="$(dpkg-deb --contents "${debs[0]}")"
temporary="$(mktemp -d)"
(cd "$temporary" && "${appimages[0]}" --appimage-extract >/dev/null)
for resource in THIRD_PARTY-NOTICES.md SECURITY.md PRIVACY.md \
        USING_THE_INSTALLER.md RUST-THIRD-PARTY-LICENSES.html; do
    grep -Fq "/$resource" <<<"$deb_contents" || {
        echo "The Debian package omits $resource." >&2
        exit 1
    }
    find "$temporary/squashfs-root" -type f -name "$resource" -print -quit | grep -q . || {
        echo "The AppImage omits $resource." >&2
        exit 1
    }
done

for bundle in "${debs[0]}" "${appimages[0]}"; do
    directory="$(dirname "$bundle")"
    name="$(basename "$bundle")"
    digest="$(sha256sum "$bundle" | cut -d ' ' -f 1)"
    printf '%s  %s\n' "$digest" "$name" >"$bundle.sha256"
    (cd "$directory" && sha256sum -c "$name.sha256")
done

echo "Verified $distribution_mode Linux bundles: ${debs[0]} and ${appimages[0]}"
