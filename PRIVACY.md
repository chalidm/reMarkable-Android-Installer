# Installer diagnostics and privacy

Usage counts are **always enabled** in distributed installers. Before connecting,
the first page explains the device risks and usage counts. Its single, initially
unchecked acceptance covers both; there is no separate sharing switch. The CLI's
`--acknowledge-risk` accepts the same notice. No count is sent just for opening
the installer or connecting. Source builds without a configured receiver cannot
send counts. Diagnostic logs and crash reports are not uploaded.

The receiver uses the same HTTPS server as the downloads. It retains only
integer totals for installation starts, successes and failures, completed build
downloads, verified build installations, slot switches and Android launches.
Installation/download counts can be grouped by an approved public Android build
label. Unknown builds are grouped as `other`. There are no user/tablet/session
IDs, fingerprints, IP addresses, event timestamps, error text or individual
event records in these statistics. No download credentials, diagnostic logs,
device facts, cookies or user-agent are attached to counter requests.

## Data and service notice

Downloads and counts use the same server. The server receives technical
connection information, including the connection IP address, request time,
requested file/path, response status and transfer size. We retain aggregate
usage totals and only the technical information needed to deliver, secure and
troubleshoot the service. This operational data is
separate from usage statistics; it is not used to identify users or tablets in
the counters. We do not add user IDs, device IDs or fingerprints to usage reports.

The installer reads tablet compatibility, OS/kernel, slot and installation
status over SSH to verify operations. These checks, local device bindings,
recovery records and diagnostic logs stay on the user's computer. Documents,
account data, passwords and diagnostic logs are never sent with usage reports.
The local-log contents and retention are described below.

Hosting access/error logs and download-security state are not the aggregate
count file. The operator must keep those systems within the technical-purpose
and retention policy above; the installer cannot control hosting logs. There is
no promise that connection metadata is invisible to the server or instantly
deleted by every hosting layer. The stats receiver itself never stores IPs,
identifiers, individual events or timestamps.

Counts are best effort and describe actions observed by the installer, not
unique users or tablets. No persistent queue or retry is used. Closing the app,
network failures or a crash can lose counts; a crash can leave a start without
an outcome. Booting installed Android sends only verified switch/launch counts,
without a download or installation count. Successful cached installs do not
count as a new download. Switching or launching outside the installer is not
observed. Full event definitions are in [USAGE_COUNTS.md](USAGE_COUNTS.md).

Test-compiled installers additionally make a fresh cache-busted HTTPS request for one small,
catalog-authenticated artifact in each eligible `-test` directory when the
catalog is loaded.
The selected artifact is checked once more immediately before an install
transaction starts. Booting an already installed build does not fetch the
release catalog or packages; enabled usage reporting remains best effort.
Those requests contain no tablet identity, account, document, or diagnostic log.
The package server still receives ordinary connection metadata such as IP
address, time, user agent, requested artifact/range and byte count. Ordinary
hosting access logs may retain the technical request metadata needed under
the service-purpose and retention policy above. The SSH password and diagnostic log are not uploaded.

## Local diagnostic log

Every GUI or CLI session that proceeds beyond help/version creates one JSON
Lines file on the user's computer. This is mandatory because public-test
failures can otherwise leave no useful evidence. Before an installation folder
is chosen, the GUI stages its live log in operating-system application data.
Selecting a folder moves that complete file into the new unique
`runs/install-<unique-id>/logs/` directory and removes the staged copy. CLI
installs use the same layout under `--backup-dir`; non-install CLI actions
default to `./installer-logs` or use `--log-dir`.

The log may contain:

- installer/runtime version, exact candidate source commit, host OS, and CPU
  architecture;
- release IDs, signature/manifest outcomes, and artifact transfer sizes;
- tablet model, stock OS/kernel/Quill ABI, slots, battery, free space, and a
  12-character prefix of the already-hashed eMMC CID;
- preflight results, plan type, step names, durations, reconnects, and bounded
  remote stdout/stderr; and
- complete installer error chains after redaction.

The logger excludes or redacts:

- SSH passwords and confirmation tokens;
- SSH private-key paths and all user-selected artifact/backup paths;
- custom release-index URLs, including any query string;
- custom tablet addresses and standard user-home/temp path roots;
- the full eMMC CID hash;
- documents, notebooks, account data, Wi-Fi credentials, device certificates,
  tokens, private-key contents, and Android app data.

Immediately before a confirmed Android or stock-recovery reboot, the installer
generates a one-time Ed25519 key. Its private half exists only in process
memory and is never written to a log, workspace, journal, or device. The
temporary public entry disables forwarding and PTY access and is removed after
the boot transaction completes. If the process is forcibly terminated, that
public entry has no usable private half outside the terminated process and is
removed when a later transaction stages its own entry.

Remote output is capped at 8 KiB per command, other strings at 16 KiB. On Unix,
the log directory is mode `0700` and files are mode `0600`. Shared staging and
non-install log directories retain at most 20 JSONL sessions; the oldest is
removed before a new one is created. Only files carrying that installer
component's filename prefix participate, so `--log-dir` never makes the CLI
prune another program's JSONL files. Installation logs sit in unique run
directories beside their corresponding backups and are not pruned
automatically.

The GUI does not expose the application-data path in its sidebar. **Open active
log** opens the exact current file locally, while **Save a copy…** exports only
after the user chooses a destination. The frontend contains no `fetch`,
`XMLHttpRequest`, `sendBeacon`, or support-upload command. The CLI prints the
local path. Sharing either file is a separate manual action.

## Before sharing

Open the JSONL in a text editor and inspect it. Redaction is defensive, but an
unusual operating-system or remote error could contain context not anticipated
by the logger. Share it privately when possible. Do not attach backup images,
`inventory.json`, password files, SSH keys, documents, or screenshots showing
credentials.

Delete an exported copy whenever it is no longer needed. Deleting the active
log directory is safe while the installer is closed; a new private directory
will be created next time.

## Other local data

The selected installation workspace contains a shared `downloads/` cache and
one unique `runs/install-<unique-id>/` directory per session. Downloads are
disposable and reused only after exact size and SHA-256 verification. Each
run's `backup/` and `logs/` directories are new; the installer never replaces
an earlier backup or log. Transaction journals are small recovery records and
should be retained while any recovery is pending. Stock-root backups are not
diagnostic data: the inventory contains the full device binding and the image
contains a stock root filesystem. Keep the selected workspace private and do
not delete it until exact restore is no longer needed.

Report a privacy or security defect using the private process in
[the repository security policy](SECURITY.md).
