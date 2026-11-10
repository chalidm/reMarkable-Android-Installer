# Release-signing keys

Release signing private keys never belong in this repository. The active public-key
set and threshold are provided through the build configuration together with the
public catalog URL. Installer binaries compile that
verification policy in and require at least two signatures from distinct
decoded Ed25519 public keys on the exact bytes of every published catalog and
desktop artifact. Giving one key multiple IDs is rejected and cannot satisfy
the threshold.
`config/installer-build.example.json` carries only disposable example keys used
by the non-routable example catalog.

Private keys must be generated into offline or secret-managed storage, mode
`0600` on Unix, backed up securely, and never committed, uploaded as a build
artifact, placed in a diagnostic directory, or shared with testers. The repo
ignores `/.release-private/` only as a local development guard; an offline path
outside the checkout is preferred.

Generate each initial or rotation key separately with:

```sh
cargo run --manifest-path Cargo.toml \
  -p rm-android-release-tool -- generate-key \
  --key-id installer-public-YYYY-MM \
  --private /offline/installer-public-YYYY-MM.json \
  --keys /private/build/release-public-keys.json
```

The tool refuses unsafe/duplicate/revoked IDs and will not overwrite a private
key. Signing refuses an invalid unsigned index or a group/world-readable
private key. The installer build configuration contains public keys only.
The release operator signs and cosigns with enough independent offline keys
to meet the compiled threshold, then verifies the envelope. Every catalog
requires a monotonically increasing `--sequence` and a bounded validity period.
Verification uses the same core code as the public GUI and CLI. A checksum
sidecar on the package host is never a release trust source.

## Key rotation

1. Add enough new public keys that both the old and future signing sets can meet
   the threshold while the old active keys remain trusted.
2. Publish an installer containing the expanded key set and allow time for
   adoption.
3. Sign catalogs and desktop artifacts with a threshold set containing the new
   keys.
4. In a later installer, remove superseded active keys. If an ID must never be
   trusted again, add it to `revoked` with `revoke-key` and publish that
   installer.

Do not reuse a key ID. Keep enough trusted overlap that currently supported
installers can verify the release index during rotation.

Revoked and active key IDs are public verification metadata. Put them in the
distribution's build configuration; the checked-in file retains example keys.

## Desktop artifact signatures

Native packaging creates executables/packages and checksums. Before distributing
them, use the release tool to sign and cosign each artifact. The optional
`scripts/sign-release-artifact.sh ARTIFACT PLATFORM SOURCE_COMMIT BUILD_ID SIGNING_CONFIG`
helper accepts a separate external JSON file containing `trusted_release_keys`
and `release_signing_private_key_files` (absolute paths to offline key files).
That signing configuration is never the installer build configuration and is
not embedded in the executable. Keep it outside this repository.

## Suspected compromise

Stop signing and publishing immediately. Generate enough new offline keys to
restore an independent threshold, remove compromised public keys from `keys`,
add their IDs to `revoked`, build and publish a new installer through an
independently verified channel, threshold-sign new metadata and desktop
artifacts, withdraw old installers/releases, and publish an advisory.

Revocation is compiled into the installer. It cannot retroactively change an
old binary. If attackers obtained enough keys to satisfy that old binary's
threshold, withdrawing and replacing old installer binaries is mandatory.
