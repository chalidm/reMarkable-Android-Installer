# Third-party notices

The reMarkable Android installer source is licensed under
GPL-3.0-or-later, Copyright (C) 2026 Chalid Raqami and contributors. See
[LICENSE](LICENSE).

The installer uses Rust crates from crates.io. Their exact versions and
checksums are pinned in `Cargo.lock` and `src-tauri/Cargo.lock`; no crate source
or runtime image is vendored in this repository. Production Windows builds run
`cargo-about` 0.8.4 against the locked Windows dependency graph and bundle the
resulting `RUST-THIRD-PARTY-LICENSES.html`. The reviewed compatible licence set
is in `about.toml`, and the build fails if a selected dependency has no accepted
licence text.

The application icon is part of this project and is distributed under
GPL-3.0-or-later. Tauri, Tokio, Serde, rustls, russh and the remaining selected
dependencies retain their own copyright and licence notices in the generated
HTML file.

Runtime payloads downloaded by the installer are separate works produced by
the [reMarkable Android port](https://github.com/chalidm/reMarkable-Android).
They are not committed to or attached to releases of this repository. Their
distribution feed carries the port's notices, provenance, checksums,
and signed schema-5 release index. That index authenticates the exact
corresponding-source archive published at a credential-free HTTPS endpoint and
exposes it to every payload recipient at no additional charge.

The installer is an independent community project and is not affiliated with
or endorsed by reMarkable AS. “reMarkable” is used only to identify compatible
hardware.
