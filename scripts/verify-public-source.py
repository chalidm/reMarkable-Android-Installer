#!/usr/bin/env python3
"""Check the files selected for publication, without printing matching secrets."""
import json
from pathlib import Path
import re
import subprocess

root = Path(__file__).resolve().parents[1]
paths = subprocess.check_output(['git', '-C', str(root), 'ls-files', '-z']).split(b'\0')
forbidden = re.compile(
    rb'package_access|package[-_]access|PackageAccess|/gateway/|RM_GATEWAY_|X-RM-Access|'
    rb'rm-android-installer-(?:access|challenge|request)-v1|derived_key_hex|'
    rb'token_secret_hex|'
    rb'-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----', re.I)
for encoded in paths:
    if not encoded:
        continue
    relative = encoded.decode()
    if relative.startswith('server/'):
        raise SystemExit('Server implementation must not be included in public installer source')
    if relative == 'scripts/verify-public-source.py':
        continue
    path = root / relative
    if path.is_symlink() or not path.is_file():
        raise SystemExit(f'Publication file is not a regular file: {relative}')
    data = path.read_bytes()
    # Negative UI and transport assertions deliberately name the removed
    # protocol. They are test expectations, not runtime download support.
    if relative.endswith('.rs'):
        data = data.split(b'#[cfg(test)]', 1)[0]
    if relative == 'ui/tests/contracts.test.cjs':
        data = b'\n'.join(line for line in data.splitlines() if not line.startswith(b'assert'))
    if forbidden.search(data):
        raise SystemExit(f'Private download implementation or credential marker in {relative}')
config = json.loads((root / 'config/installer-build.example.json').read_text())
if set(config) != {'schema', 'distribution_mode', 'minimum_catalog_sequence',
                  'release_index_url', 'project_links', 'trusted_release_keys'}:
    raise SystemExit('Unexpected public configuration fields')
print('Public source contains only the direct-download implementation.')
