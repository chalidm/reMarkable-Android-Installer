#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
example_keys="$(mktemp)"
cleanup() { rm -f -- "$example_keys"; }
trap cleanup EXIT HUP INT TERM
python3 - "$root/config/installer-build.example.json" "$example_keys" <<'PY'
import json, pathlib, sys
document = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
pathlib.Path(sys.argv[2]).write_text(
    json.dumps(document["trusted_release_keys"]) + "\n", encoding="utf-8"
)
PY

cargo fmt --manifest-path "$root/Cargo.toml" --all -- --check
cargo clippy --locked --manifest-path "$root/Cargo.toml" --workspace --all-targets -- -D warnings
cargo test --locked --manifest-path "$root/Cargo.toml" --workspace
cargo fmt --manifest-path "$root/src-tauri/Cargo.toml" -- --check
cargo clippy --locked --manifest-path "$root/src-tauri/Cargo.toml" --all-targets -- -D warnings
cargo test --locked --manifest-path "$root/src-tauri/Cargo.toml"
node --check "$root/ui/app.js"
node --check "$root/ui/logic.js"
node --check "$root/ui/recovery-review.js"
node "$root/ui/tests/logic.test.cjs"
node "$root/ui/tests/contracts.test.cjs"
node "$root/ui/tests/stock-recovery.test.cjs"
node "$root/ui/tests/recovery-review.test.cjs"
node "$root/ui/tests/run-progress.test.cjs"
node "$root/ui/tests/stock-update.test.cjs"
node "$root/ui/tests/host-power.test.cjs"
node "$root/ui/tests/host-trust.test.cjs"
python3 "$root/scripts/tests/test-stock-preparation.py"
python3 "$root/scripts/tests/test-uninstall-runtime.py"
python3 "$root/scripts/tests/test-stock-pin-boot.py"
python3 "$root/scripts/tests/test-stock-kernel-identity.py"
python3 "$root/scripts/tests/test-release-packaging.py"
python3 "$root/scripts/tests/test-path-remap.py"
if command -v pwsh >/dev/null 2>&1; then
    pwsh -NoProfile -File "$root/scripts/tests/test-windows-notices.ps1"
else
    echo 'PowerShell notice-packaging execution is covered by the Windows CI job (pwsh unavailable locally).'
fi

for document in \
        "$root/src-tauri/tauri.conf.json" \
        "$root/src-tauri/tauri.windows.conf.json" \
        "$root/src-tauri/tauri.linux.conf.json" \
        "$root/src-tauri/tauri.macos.conf.json" \
        "$root/src-tauri/capabilities/main-window.json" \
        "$root/config/installer-build.example.json" \
        "$root/manifest/releases.example.json" \
        "$root/manifest/releases.example.signed.json"; do
    python3 -m json.tool "$document" >/dev/null
done
# The checked-in example has a fixed expiry, so verify it as of its own issue
# time. Real catalogs are never verified this way; the tool defaults to the clock.
example_issued="$(python3 - "$root/manifest/releases.example.signed.json" <<'PY'
import json, pathlib, sys
print(json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))["issued_unix"])
PY
)"
cargo run -q --locked --manifest-path "$root/Cargo.toml" \
    -p rm-android-release-tool -- verify \
    --keys "$example_keys" \
    --input "$root/manifest/releases.example.signed.json" \
    --at-unix "$example_issued"
python3 - "$root/manifest/releases.example.json" \
    "$root/manifest/releases.example.signed.json" <<'PY'
import base64
import json
import pathlib
import sys

unsigned = pathlib.Path(sys.argv[1]).read_bytes()
envelope = json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
payload = base64.b64decode(envelope["payload_base64"], validate=True)
if payload != unsigned:
    raise SystemExit("signed example does not contain the checked-in unsigned index")
PY

grep -Fq 'pub const SUPPORTED_SCHEMA: u32 = 5;' "$root/core/src/manifest.rs"
grep -Fq 'pub const SIGNATURE_SCHEMA: u32 = 3;' "$root/core/src/manifest.rs"
grep -Fq 'reMarkable-Android/release-index/v3' "$root/core/src/manifest.rs"
grep -Fq 'verify_strict' "$root/core/src/manifest.rs"
grep -Fq 'trusted.threshold < 2' "$root/core/src/manifest.rs"
grep -Fq 'catalog signature threshold was not met' "$root/core/src/manifest.rs"
grep -Fq 'minimum_catalog_sequence' "$root/core/src/build_config.rs"
grep -Fq 'CatalogTrustStore' "$root/src-tauri/src/main.rs"
grep -Fq 'HostKeyTrustStore' "$root/src-tauri/src/main.rs"
grep -Fq 'different physical tablet' "$root/runtime/src/host_trust.rs"
grep -Fq 'adjacent_checksum_files_trusted' "$root/src-tauri/src/main.rs"
grep -Fq 'highest_sequence' "$root/runtime/src/catalog_trust.rs"
grep -Fq 'corresponding_source' "$root/core/src/manifest.rs"
grep -Fq 'does not offer corresponding source' "$root/core/src/manifest.rs"
grep -Fq '"schema": 5' "$root/manifest/releases.example.json"
grep -Fq '"corresponding_source"' "$root/manifest/releases.example.json"
grep -Fq 'downloads.example.invalid' "$root/manifest/releases.example.json"
grep -Fq 'RM_INSTALLER_RUNTIME_BUILD_CONFIG_JSON' "$root/core/src/build_config.rs"
grep -Fq 'RM_INSTALLER_BUILD_CONFIG' "$root/core/build.rs"
grep -Fq 'verify_live_test_artifact' "$root/cli/src/main.rs"
grep -Fq 'verify_live_test_artifact' "$root/src-tauri/src/main.rs"
grep -Fq 'rm_test_probe' "$root/runtime/src/network.rs"
grep -Fq 'id="reload-releases"' "$root/ui/index.html"
grep -Fq 'data-stage="actions"' "$root/ui/index.html"
grep -Fq 'id="boot-installed" aria-describedby="action-android-detail"' "$root/ui/index.html"
grep -Fq 'id="pick-backup-dir"' "$root/ui/index.html"
grep -Fq 'InstallationWorkspace::allocate' "$root/src-tauri/src/main.rs"
grep -Fq 'diagnostics.relocate(&workspace.logs)' "$root/src-tauri/src/main.rs"
grep -Fq 'download_cache_hit' "$root/runtime/src/executor.rs"
grep -Fq 'digest == expected_sha256' "$root/runtime/src/executor.rs"
grep -Fq 'rejects hard links, device nodes, FIFOs' "$root/runtime/src/executor.rs"
grep -Fq 'writes through prior symlink' "$root/runtime/src/executor.rs"
grep -Fq 'FILE_ATTRIBUTE_REPARSE_POINT' "$root/runtime/src/workspace.rs"
grep -Fq 'backup: run.join("backup")' "$root/runtime/src/workspace.rs"
grep -Fq '© 2026 Chalid Raqami' "$root/ui/index.html"
grep -Fq 'Choose a folder for the stock backup before continuing' "$root/src-tauri/src/main.rs"
grep -Fq 'core:event:allow-listen' "$root/src-tauri/capabilities/main-window.json"
grep -Fq 'core:event:allow-unlisten' "$root/src-tauri/capabilities/main-window.json"
grep -Fq 'invoke("current_progress")' "$root/ui/app.js"
grep -Fq 'api.prevent_close()' "$root/src-tauri/src/main.rs"
grep -Fq 'inactive system slot unfinished' "$root/src-tauri/src/main.rs"
grep -Fq '"productName": "reMarkable Android"' "$root/src-tauri/tauri.conf.json"
grep -Fq '"title": "Android for reMarkable - Installer - Unofficial"' \
    "$root/src-tauri/tauri.conf.json"
grep -Fq '"width": 1080' "$root/src-tauri/tauri.conf.json"
grep -Fq '"height": 820' "$root/src-tauri/tauri.conf.json"
grep -Fq 'id="open-log">Open active log' "$root/ui/index.html"
grep -Fq 'open_active_log' "$root/src-tauri/src/main.rs"
grep -Fq 'id="open-github">GitHub' "$root/ui/index.html"
grep -Fq 'id="open-website">Website' "$root/ui/index.html"
grep -Fq '<img class="mark" src="app-icon.png"' "$root/ui/index.html"
test -s "$root/ui/app-icon.png"
test -s "$root/src-tauri/icons/app-icon-source.png"
test -s "$root/src-tauri/icons/icon.ico"
test -s "$root/src-tauri/icons/icon.icns"
grep -Fq 'installer_build_config().project_links' "$root/src-tauri/src/main.rs"
grep -Fq 'systemd-inhibit --what=idle:sleep' "$root/runtime/src/device.rs"
grep -Fq 'keepalive_interval: Some' "$root/runtime/src/device.rs"
grep -Fq 'AWAKE_HEARTBEAT_INTERVAL' "$root/runtime/src/device.rs"
# The stock-return rollback must never race the tablet's own shutdown: bring the
# Android runtime down first, and only undo an armed selector when systemd
# positively reports a live system with no shutdown queued.
grep -Fq 'stage=stop-android-runtime' "$root/runtime/src/device.rs"
grep -Fq 'systemctl stop rm-android-container.service' "$root/runtime/src/device.rs"
grep -Fq 'rm_selector_revert_is_safe || exit 0' "$root/runtime/src/device.rs"
grep -Fq 'STOCK_RETURN_WATCHDOG_SECONDS' "$root/runtime/src/device.rs"
grep -Fq 'if ! systemctl --no-block reboot; then' "$root/runtime/src/device.rs"
if grep -Fq 'sleep 45' "$root/runtime/src/device.rs"; then
    echo 'INVALID  stock-return rollback still uses the 45-second timer that raced shutdown' >&2
    exit 1
fi
grep -Fq 'RMINSTALLER_AWAKE_PULSE' "$root/runtime/src/device.rs"
grep -Fq 'AWAKE_HEARTBEAT_TIMEOUT' "$root/runtime/src/device.rs"
grep -Fq 'key_wakeup = 143' "$root/runtime/helpers/tablet_awake.c"
grep -Fq '#define RM_INSTALLER_AWAKE_TIMEOUT_SECONDS 600' \
    "$root/runtime/helpers/tablet_awake.c"
grep -Fq 'sys_ppoll = 73' "$root/runtime/helpers/tablet_awake.c"
grep -Fq 'RMINSTALLER_AWAKE_TIMEOUT' "$root/runtime/helpers/tablet_awake.c"
grep -Fq '/dev/uinput' "$root/runtime/helpers/tablet_awake.c"
test -s "$root/runtime/assets/rm-installer-tablet-awake-aarch64"
file "$root/runtime/assets/rm-installer-tablet-awake-aarch64" | \
    grep -Fq 'ARM aarch64'
file "$root/runtime/assets/rm-installer-tablet-awake-aarch64" | \
    grep -Fq 'statically linked'
grep -Fq 'safety_recheck_reconnect_started' "$root/runtime/src/executor.rs"
if grep -R -Eq --exclude-dir=target --exclude-dir=dist \
        'backup_copy|backup-copy|discover_automatic_backup|automatic_backup_set' \
        "$root/core/src" "$root/runtime/src" "$root/cli/src" "$root/src-tauri/src" \
        "$root/ui/app.js" "$root/ui/index.html" "$root/ui/logic.js"; then
    echo 'INVALID  installer still contains backup-copy or backup-discovery behavior' >&2
    exit 1
fi
if grep -Eq 'Files on this computer|Release list address|id="change-source"' \
        "$root/ui/index.html"; then
    echo 'INVALID  desktop GUI still exposes a mutable or local release source' >&2
    exit 1
fi
if grep -Eq 'RM_INSTALLER_MANIFEST|use_local_release|pick_artifact' \
        "$root/src-tauri/src/main.rs"; then
    echo 'INVALID  desktop backend still exposes a runtime release-source override' >&2
    exit 1
fi
if grep -R -F --exclude-dir=target --exclude-dir=dist --exclude='*.lock' --exclude='verify.sh' \
        'github.com/chalidm/reMarkable-Android/releases' "$root"; then
    echo 'INVALID  installer source still publishes runtime payloads through the port repository' >&2
    exit 1
fi
grep -Fq 'github.com/chalidm/reMarkable-Android-Installer' "$root/src-tauri/Cargo.toml"
grep -Fq 'github.com/chalidm/reMarkable-Android-Installer' "$root/src-tauri/tauri.conf.json"

grep -Fq 'workflow_dispatch:' "$root/.github/workflows/ci.yml"
grep -Fq 'permissions:' "$root/.github/workflows/ci.yml"
grep -Fq 'contents: read' "$root/.github/workflows/ci.yml"
grep -Fq 'persist-credentials: false' "$root/.github/workflows/ci.yml"
if grep -Eq 'gh release create|contents:[[:space:]]*write|release_signing_private_key' \
        "$root/.github/workflows/ci.yml"; then
    echo 'INVALID  GitHub workflow can publish or access offline signing material' >&2
    exit 1
fi
grep -Fq 'build-linux-installer.sh' "$root/.github/workflows/ci.yml"
grep -Fq 'build-macos-installer.sh' "$root/.github/workflows/ci.yml"
grep -Fq 'runs-on: macos-15' "$root/.github/workflows/ci.yml"
grep -Fq 'Build ad-hoc-signed smoke bundle' "$root/.github/workflows/ci.yml"
grep -Fq 'duplicate active public key material' "$root/core/src/manifest.rs"
grep -Fq 'catalog-trust.lock' "$root/runtime/src/catalog_trust.rs"
grep -Fq 'tablet-host-trust.lock' "$root/runtime/src/host_trust.rs"
grep -Fq 'O_NOFOLLOW' "$root/runtime/src/digest.rs"
grep -Fq 'O_NOFOLLOW' "$root/runtime/src/executor.rs"
if grep -Fq 'redroid-rootfs.squashfs' "$root/.github/workflows/ci.yml"; then
    echo 'INVALID  public installer release workflow uploads runtime payloads' >&2
    exit 1
fi
while IFS= read -r action; do
    action="${action%% #*}"
    ref="${action##*@}"
    [[ "$ref" =~ ^[0-9a-f]{40}$ ]] || {
        echo "INVALID  GitHub Action is not pinned to a commit: $action" >&2
        exit 1
    }
done < <(sed -n 's/^[[:space:]]*- uses: //p' "$root/.github/workflows/ci.yml")

grep -Fq '/dist/' "$root/.gitignore"
grep -Fq '/.release-private/' "$root/.gitignore"
if git -C "$root" ls-files | grep -E \
        '\.(squashfs|img|tar|apk|odex|vdex|pfx|p12|pem|der|pk8|jks|keystore|key)$'; then
    echo 'INVALID  generated payload, application, or private-key material is tracked' >&2
    exit 1
fi
if git -C "$root" grep -EIn \
        -e '-----BEGIN ([A-Z0-9 ]+ )?PRIVATE KEY-----|gh[pousr]_[A-Za-z0-9_]{24,}|sk_(live|test)_[A-Za-z0-9]{20,}' \
        -- ':!scripts/verify.sh'; then
    echo 'INVALID  published source appears to contain a private key or service credential' >&2
    exit 1
fi
python3 - "$root" <<'PY'
import json
import pathlib
import subprocess
import sys

root = pathlib.Path(sys.argv[1])
allowed_sidecar = "config/installer-build.example.json"
tracked = subprocess.run(
    ["git", "-C", str(root), "ls-files", "-z"],
    check=True,
    stdout=subprocess.PIPE,
).stdout.split(b"\0")
for encoded in tracked:
    if not encoded:
        continue
    relative = encoded.decode("utf-8", "surrogateescape")
    path = root / relative
    if path.is_symlink() or not path.is_file() or path.stat().st_size > 8 * 1024 * 1024:
        continue
    data = path.read_bytes()
    if not data.lstrip().startswith((b"{", b"[")):
        continue
    try:
        candidate = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError):
        continue
    if isinstance(candidate, dict) and "secret_key_base64" in candidate:
        raise SystemExit(f"INVALID  private release key is tracked as {relative}")
PY
python3 - "$root/config/installer-build.example.json" <<'PY'
import json
import pathlib
import sys
import urllib.parse

document = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
urls = [
    document["release_index_url"],
    *document["project_links"].values(),
]
if any(urllib.parse.urlsplit(value).hostname is None or not urllib.parse.urlsplit(value).hostname.endswith(".invalid") for value in urls):
    raise SystemExit("published build sidecar example contains a routable URL")
PY

grep -Fq 'RM_ANDROID_KERNEL_RELEASE=6.12.49+git+f21cbcc9ed9a' \
    "$root/config/default-device.env"
grep -Fq 'include_str!("../../config/default-device.env")' "$root/core/src/manifest.rs"
grep -Fq 'version = "=0.60.3"' "$root/runtime/Cargo.toml"
grep -Fq 'default-features = false' "$root/runtime/Cargo.toml"
grep -Fq 'verify_signed_release_index' "$root/cli/src/main.rs"
grep -Fq 'verify_signed_release_index' "$root/src-tauri/src/main.rs"
grep -Fq 'option_env!("RM_INSTALLER_BUILD_ID")' "$root/cli/src/main.rs"
grep -Fq 'option_env!("RM_INSTALLER_BUILD_ID")' "$root/src-tauri/src/main.rs"
grep -Fq 'export_diagnostic_log' "$root/src-tauri/src/main.rs"
grep -Fq 'The diagnostic log stays on this computer and is never uploaded automatically.' "$root/ui/index.html"
grep -Fq 'Not affiliated with or endorsed by reMarkable AS' "$root/ui/index.html"

remote="$root/core/src/remote.rs"
for unit in boot-reason-check.service boot-reason-check-shutdown.service \
        rm-apply-ota.service rm-emergency.service rm-reset-boot-count.service \
        rm-sanity.service rm-sanity.timer swupdate.service swupdate.socket \
        swupdate-progress.service update-engine.service xovi-boot.service \
        xovi-tripletap.service; do
    grep -Fq "$unit" "$remote" || {
        echo "INVALID  installer omits Android-slot mask $unit" >&2
        exit 1
    }
done
# shellcheck disable=SC2016
grep -Fq 'test "$(readlink "$path")" = /dev/null' "$remote"
grep -Fq 'boot_state_dir="$7"' "$remote"
grep -Fq 'oci_relative=usr/lib/remarkable-android/oci/config.json' "$remote"
grep -Fq 'rm-installer-oci-config.$$' "$remote"

for document in "$root/LICENSE" "$root/THIRD_PARTY-NOTICES.md" \
        "$root/SECURITY.md" "$root/PRIVACY.md" \
        "$root/docs/USING_THE_INSTALLER.md" "$root/keys/README.md"; do
    test -s "$document"
done
# Every tracked Markdown file is a published document. A working note or plan
# therefore cannot be published by accident, whatever it is called.
if git -C "$root" ls-files '*.md' | grep -Ev \
        '^(README|PRIVACY|SECURITY|THIRD_PARTY-NOTICES|USAGE_COUNTS)\.md$|(^|/)README\.md$|^docs/USING_THE_INSTALLER\.md$'; then
    echo 'INVALID  a Markdown file that is not a published document is tracked' >&2
    exit 1
fi
if git -C "$root" grep -Ein \
        'next steps|roadmap|work[- ]in[- ]progress|future work|remaining work|open questions|release readiness|testing notes' \
        -- README.md PRIVACY.md SECURITY.md docs keys; then
    echo 'INVALID  installer documentation contains planning notes' >&2
    exit 1
fi
bash -n "$root/scripts/build-tablet-awake-helper.sh"
bash -n "$root/scripts/build-linux-installer.sh"
bash -n "$root/scripts/build-macos-installer.sh"
bash -n "$root/scripts/generate-rust-licenses.sh"
python3 "$root/scripts/verify-public-source.py"
echo 'Installer source and publication checks passed'
