#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Chalid Raqami
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[[ $# == 5 ]] || {
    echo 'usage: sign-release-artifact.sh ARTIFACT PLATFORM SOURCE_COMMIT BUILD_ID SIGNING_CONFIG' >&2
    exit 2
}
artifact="$1"
platform="$2"
source_commit="$3"
build_id="$4"
build_config="$5"
[[ -f "$artifact" && -f "$build_config" ]] || {
    echo 'The artifact and signing configuration must both exist.' >&2
    exit 2
}

temporary="$(mktemp -d)"
cleanup() { rm -rf -- "$temporary"; }
trap cleanup EXIT HUP INT TERM
keys="$temporary/trusted-release-keys.json"
private_list="$temporary/private-keys.list"
python3 - "$build_config" "$keys" "$private_list" <<'PY'
import json
import os
import pathlib
import sys

document = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
trusted = document.get("trusted_release_keys")
private = document.get("release_signing_private_key_files")
if not isinstance(trusted, dict) or trusted.get("schema") != 2:
    raise SystemExit("signing configuration lacks the trusted threshold key policy")
threshold = trusted.get("threshold")
if not isinstance(threshold, int) or threshold < 2:
    raise SystemExit("signing configuration has an unsafe signature threshold")
if not isinstance(private, list) or len(private) < threshold:
    raise SystemExit("signing configuration lacks enough independent signing keys")
pathlib.Path(sys.argv[2]).write_text(
    json.dumps(trusted, indent=2, sort_keys=True) + "\n", encoding="utf-8"
)
with pathlib.Path(sys.argv[3]).open("wb") as output:
    for value in private:
        if not isinstance(value, str) or not os.path.isabs(value):
            raise SystemExit("private signing key paths must be absolute")
        output.write(os.fsencode(value) + b"\0")
PY
chmod 0600 "$keys" "$private_list"
mapfile -d '' private_keys < "$private_list"
signature="$artifact.sig.json"
rm -f -- "$signature"

cargo run -q --locked --manifest-path "$root/Cargo.toml" \
    -p rm-android-release-tool -- sign-artifact \
    --private "${private_keys[0]}" --artifact "$artifact" --output "$signature" \
    --source-commit "$source_commit" --build-id "$build_id" --platform "$platform"
for ((index = 1; index < ${#private_keys[@]}; ++index)); do
    cargo run -q --locked --manifest-path "$root/Cargo.toml" \
        -p rm-android-release-tool -- cosign-artifact \
        --private "${private_keys[index]}" --artifact "$artifact" \
        --input "$signature" --output "$signature"
done
cargo run -q --locked --manifest-path "$root/Cargo.toml" \
    -p rm-android-release-tool -- verify-artifact \
    --keys "$keys" --artifact "$artifact" --input "$signature"
chmod 0644 "$signature"
