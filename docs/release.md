<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Release process

`mb-printer-cli` uses one SemVer value across `Cargo.toml`, `Cargo.lock`, the
changelog heading and the Git tag. Release tags are exactly
`vMAJOR.MINOR.PATCH`. The `mb-printer-core` and `mb-printer-native`
dependency requirements follow the printer SDK instead: they name the version
in `VERSION` of the mb-printer-sdk checkout at `.github/printer-sdk-ref`
(0.2.0 now), whatever the CLI's own version is. The release workflow rejects a
tag that does not match, a missing or duplicated changelog heading, pending
bullet entries under `Unreleased`, or printer crate requirements that differ
from the pinned printer SDK's `VERSION`.

Before creating a tag, finalize the changelog and run:

```sh
scripts/pin_sdk.sh printer <merged-printer-sdk-commit>
scripts/pin_sdk.sh studio <merged-studio-sdk-commit>
scripts/check_sdk_pin.sh printer ../mb-printer-sdk
scripts/check_sdk_pin.sh studio ../mb-studio-sdk
scripts/check_release_version.sh v0.1.0
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

Build a local candidate from a clean commit into a directory outside the
working tree:

```sh
scripts/build_release_candidate.sh /tmp/mb-printer-cli-0.1.0
```

Linux feature-complete candidates use `bluetooth-linux`, which vendors D-Bus;
runtime hardware acceptance still requires BlueZ and adapter permission. A
Linux build using only the portable `bluetooth` feature instead needs
`pkg-config` and D-Bus development headers.

The CLI pins each SDK to one commit, used by CI, tagged releases, and local
release candidates: `.github/printer-sdk-ref` for `mb-printer-sdk` and
`.github/studio-sdk-ref` for `mb-studio-sdk`. Each pin must be a full commit on
its SDK's `origin/main`; update it only after the required SDK change is merged.
`scripts/pin_sdk.sh` with no arguments pins both SDKs to their `main`. CI and the
release workflow check out both SDKs at their pins beside the CLI and run
`scripts/check_sdk_pin.sh` on each. Cargo builds the printer crates from
`mb-printer-sdk` and the document commands from `mb-studio-sdk`'s
`mb-studio-render`. A local uncommitted SDK worktree is never a valid
substitute for a pin.

The candidate script uses locked dependencies and the portable full local
profile (`brother-admin,bluetooth` by default), installs pinned `cargo-cyclonedx` 0.5.7
in an isolated temporary tool root when needed, and emits:

- the host binary and its individual SHA-256 file;
- a CycloneDX 1.5 JSON SBOM;
- a deterministic gzip-compressed source archive from committed `HEAD`;
- `LICENSE`, `NOTICE.md`, `THIRD_PARTY_LICENSES.md`, and aggregate
  `SHA256SUMS`.

It reconstructs the CLI from its committed `HEAD` and each SDK from its pinned
commit, installs the CLI into a new temporary Cargo root, and executes the
installed binary's `--version`. Any dirty CLI worktree, invalid SDK pin, build,
checksum, SBOM, archive, installation, or version failure stops the candidate
build. Set
`MB_PRINTER_RELEASE_FEATURES` only when deliberately producing a documented
platform-specific feature variant. Linux candidates that include RFCOMM use
`MB_PRINTER_RELEASE_FEATURES=brother-admin,bluetooth-linux`.

Inspect every file and verify `sha256sum -c SHA256SUMS` before signing a tag.
Push the SDK and wait for its release and registry publication before pushing
the CLI tag; the CLI package requires the printer crates at the version in
the pinned printer SDK's `VERSION` (0.2.0 at `.github/printer-sdk-ref`).
Repository creation, registry credentials, branch protection, tag signing,
pushes and GitHub release publication are deliberately outside the script.
