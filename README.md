# reMarkable Android Installer

A desktop GUI and CLI for installing Android on the reMarkable Paper Pro and
Paper Pro Move. It downloads a signed release catalog and runtime artifacts
using ordinary HTTPS GET requests, including resumable downloads.

The download transport requires no account, access code, bearer token, shared
secret or authentication service. Tablet SSH authentication is still required
to inspect the user's device and carry out an approved installation.

## Build

This is a Rust workspace with a Tauri desktop frontend. The workspace contains
the core device rules, runtime, CLI and release-signing tool. The GUI has its own
Cargo manifest and lockfile under `src-tauri/`.

```sh
cargo test --locked --workspace
cargo build --locked --release -p rm-android-cli
cd src-tauri
cargo tauri build --no-bundle -- --locked
```

Native Linux builds require the WebKitGTK 4.1 development libraries and normal
Tauri build dependencies. Windows requires the Rust/MSVC toolchain and WebView2;
macOS requires the Apple developer tools. `make verify` runs formatting,
Clippy, Rust tests, frontend contracts and source checks.

The example configuration deliberately uses a non-routable HTTPS host and
disposable public verification keys. To build a functional distribution, copy
`config/installer-build.example.json`, set your public catalog URL, public
verification keys, project links and distribution mode, then compile with
`RM_INSTALLER_BUILD_CONFIG=/absolute/path/to/installer-build.json`.
No private key or download credential belongs in that file.

```sh
./scripts/build-linux-installer.sh --build-config /path/to/installer-build.json
# Windows: ./scripts/build-windows-portable.ps1 -BuildConfig C:\build\installer-build.json
# macOS: ./scripts/build-macos-installer.sh --build-config /path/to/installer-build.json
```

Build products and downloaded assets are ignored. Commit the reviewed source
before packaging so each binary carries its exact source commit.

Windows packaging also requires `cargo-about` 0.8.4. It generates notices from
the locked Windows dependency graph and fails if licence generation or a required
document is missing. Distribute the complete `src-tauri/target/release/portable/`
directory, including `RUST-THIRD-PARTY-LICENSES.html`, `LICENSE` and the accompanying
notices and user/security/privacy documents, not the EXE alone.

## Hosting a public feed

Serve `releases.json` and its referenced immutable artifact files directly from
an HTTPS static host. Use final URLs: the installer rejects redirects. Range
requests support interrupted downloads; a server that returns a full response
can also be used. Every artifact's exact size and SHA-256 must match the signed
catalog. Serve the corresponding-source archive at its signed public URL too.

The example manifests show the required device, stock version, kernel and
display-library metadata. The `rm-android-release-tool` commands `sign`,
`cosign` and `verify` create and verify catalog envelopes; signing keys are
supplied separately by the release operator. Consult the tool's command usage
for the required paths, sequence, expiry and signatures. Its `sign-artifact`,
`cosign-artifact` and `verify-artifact` commands support detached signatures
for desktop packages.

Changing artifact URLs changes signed metadata: produce a new catalog sequence
and signatures before hosting it. A server that requires download credentials
cannot serve this edition. This repository supplies no live runtime feed;
select and publish your public feed before distributing a functional build.

Adding a port release does not require rebuilding the installer if the catalog
remains compatible with its supported devices and compiled trust policy.

A port that supports several stock OS releases is published as one catalog
entry per tablet and stock release. Each entry names its own stock version,
kernel and display-library pins; the optional `android_slot_masks` list names
additional stock units of that release to keep masked in the Android slot. The
installer picks the entry that exactly matches the connected tablet, so
supporting a further stock release needs no installer change unless the catalog
schema itself changes.

## Device and release verification

Catalogs require the configured threshold of independent Ed25519 signatures,
valid issue/expiry times and a monotonic sequence. Cached and downloaded files
are checked against signed sizes and hashes. Removing download authentication
does not disable those checks.

The installer accepts only the precise hardware, stock OS, kernel and display
ABI described in release metadata. It preserves verified backups and the active
stock root, requires explicit consent for device writes, verifies written bytes
and records recovery state for interrupted installations. Never bypass a
preflight refusal.

See [the user guide](docs/USING_THE_INSTALLER.md), [security policy](SECURITY.md),
[privacy policy](PRIVACY.md) and [third-party notices](THIRD_PARTY-NOTICES.md).
Licensed under GPL-3.0-or-later; see [LICENSE](LICENSE).

## Usage counts and service data

Usage counts are always enabled in distributed installers. The first page
explains the risks and counts, and requires one unchecked acceptance for both
before connecting. The CLI accepts the same notice with `--acknowledge-risk`.
Counts cover installation outcomes, verified slot
switches/Android launches and approved build downloads/installations on the same
server as downloads. We retain aggregate totals and only technical service data
needed for delivery, security and troubleshooting.
See [PRIVACY.md](PRIVACY.md) and [USAGE_COUNTS.md](USAGE_COUNTS.md) for details.
