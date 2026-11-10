# Aggregate usage counts and service data

Usage counts are included with the initial device-risk acceptance and are always
enabled in distributed installers. The GUI shows the notice before connecting
and requires one initially unchecked acceptance for both risks and counts. There
is no separate sharing control. The CLI's `--acknowledge-risk` accepts both;
there is no usage opt-out flag. There is no connection/login/startup count.
Source builds without a `usage.endpoint` in the external build configuration
cannot send counts. The endpoint must be credential-free HTTPS on the same
origin as `release_index_url`, without a query or fragment.

```json
"usage": {"endpoint": "https://downloads.example.invalid/usage/v1/count"}
```

Each request contains exactly `schema: 1`, one event below, and (where applicable)
one approved build label from `config/usage-builds.json`. No device facts,
identifiers, diagnostics, authentication, user-agent, cookies, arbitrary strings
or timestamps are included. Requests run in the background, use a fresh direct
HTTPS client, have a three-second timeout and never follow redirects or retry.
No durable queue is created. The CLI allows up to one second to drain queued
counts after its operation has ended. Failed reporting never fails an action.

| Event | Counted when | Build label |
| --- | --- | --- |
| `installation_started` | A confirmed installation starts its executor transaction after local workspace/journal gates | Yes |
| `installation_succeeded` | All installation steps, Android health checks and journal completion succeed | Yes |
| `installation_failed` | A started transaction exits without successful completion, including cancellation that unwinds normally | Yes |
| `build_downloaded` | All installation artifacts finish verification and at least one artifact received new network bytes | Yes |
| `build_installed` | The newly composed Android root passes its installation verification | Yes |
| `slot_switched` | The installer verifies a boot into Android, or a stock reboot into a different slot | No |
| `android_launched` | The Android boot health check passes | No |

A build installation can pass root verification but later fail its first boot;
that increments `build_installed` and `installation_failed`. Pure cache reuse
does not increment `build_downloaded`. Resuming a partial download does if new
bytes arrive. A failed partial download does not count as a completed download.
Uninstall does not count as an installation or as a slot switch. Boot Android
performs no installation/download reporting. It keeps its existing offline
verification path. Installation also counts its verified first switch/launch.

These are action counts, not unique people or devices. Hard crashes, power loss,
a closed app or failed network delivery can leave unmatched starts or lose
outcomes. No server deduplication or per-IP rate records exist. Public callers
can submit false counts; these are approximate usage totals, not audit data.
The installer does not observe launches/switches performed by other software.

Only fixed public build labels are sent. Unknown releases become `other`.
When publishing another build, extend the registry in both installer and server;
retain previous labels so existing aggregates stay readable. Do not place custom
or per-tester labels in this registry.

## Hosting and reading counts

Downloads and usage reports reach the same server with ordinary connection
metadata, including IP address, request time, requested path, response status
and transfer size. We retain aggregate usage totals and only the technical
information needed to deliver, secure and troubleshoot the service. Hosting access/error logs must follow this policy; the installer
cannot enforce the provider's log fields or retention. No IPs, fingerprints,
identifiers or individual event records are added to the aggregate counters.
Counts are available to the operator in a private JSON file, with no public
read endpoint. Tablet operations never depend on reporting success.
