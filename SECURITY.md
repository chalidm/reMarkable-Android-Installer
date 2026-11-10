# Security policy

## Supported versions

Security fixes are provided for the latest published installer public-test
release and its explicitly listed Paper Pro or Paper Pro Move stock baseline. Development
branches, loose local manifests, older installers, other reMarkable models, and
unlisted stock builds are unsupported.

## Reporting a vulnerability

Use GitHub's private vulnerability-reporting flow:

<https://github.com/chalidm/reMarkable-Android-Installer/security/advisories/new>

Include the installer version/commit, release ID, host OS, supported stock
version, affected stage, expected and observed behavior, and the smallest safe
reproduction. If relevant, attach an inspected, manually exported diagnostic
JSONL privately.

Do not open a public issue containing an SSH password, private key, signing
key, device certificate, full eMMC CID, Wi-Fi/account data, document/notebook,
backup image, or unredacted backup inventory. Do not probe or operate another
person's tablet without explicit authorization.

## Safety-sensitive reports

If an inactive-root write may have started, stop further installation attempts,
keep the selected installation workspace and the installer state directory, boot stock if it is
already available, and use only the documented verified Recovery flow. Never
write an eMMC boot area, bootloader, partition table, active stock root, or
encrypted user-data partition as an improvised fix.

Release-index signing-key compromise, signature bypass, arbitrary remote-command
injection, active-slot writes, backup-verification bypass, credential/log
disclosure, or a failure that can defeat stock fallback should be reported
privately before public discussion.

## Disclosure and release integrity

Maintainers will validate the report, preserve relevant artifacts, and publish
a fix/advisory when the impact is understood. The GitHub Release holds only
the desktop applications and their checksums. The portable Windows executable
is intentionally unsigned for this hobby project, so recipients must verify its
published SHA-256 and should expect Unknown publisher or SmartScreen warnings.
The separate runtime feed carries exact sidecars, provenance, notices, and a
signed index. A credential-free HTTPS endpoint carries the
corresponding-source archive, whose URL, size, and digest are authenticated by
that index. A revoked index key is enforced only by installer
binaries containing the updated trusted-key set; old binaries must also be
withdrawn after a key compromise.

The feed host and every adjacent checksum file are untrusted inputs. Installer
artifacts are accepted only when their filename, exact size, and SHA-256 match
the values inside the domain-separated catalog. Cache entries and partial
downloads must be non-redirected regular files; symbolic links and Windows
reparse points are rejected before they can be read or written. Every catalog
and distributed desktop artifact needs at least two distinct valid Ed25519
signatures from distinct decoded public keys in the compiled active-key set.
Reusing one public key under multiple IDs cannot satisfy the threshold. Those
private keys are offline, independently stored,
and absent from the server bundle and GitHub Actions. Signed issue/expiry
times, a compiled sequence floor, and the highest previously authenticated
local sequence bound replay. Catalog-sequence and SSH host-identity state
changes are process-locked and atomically replaced. A fully compromised host
can deny service or return unchanged genuine bytes; it cannot substitute
installable bytes or authorize a new digest. Replacing the installer
executable itself or compromising enough offline keys to meet the threshold is
outside that guarantee. Publish the
detached threshold-signature envelope and checksum through an independent
channel with each desktop build.

## Public downloads

Catalogs and artifacts are served by an ordinary HTTPS host. The installer sends
no download credentials. Public verification keys, catalog URL and project links
are build configuration; release signing private keys remain external and are
never embedded. The example uses non-routable URLs and disposable public keys.

HTTPS validation, redirect refusal, signed metadata and exact artifact checks
apply to every public download. Tablet SSH authentication and device-write
consent remain required.
