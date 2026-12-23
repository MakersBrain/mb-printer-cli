<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Migration and troubleshooting

The binary is `mb-printer`; Python imports and `mbprint` are intentionally not
retained. The CLI reads v4 and v5 label documents and writes only strict
portable v4; it no longer reads version 3 label documents, which `document
validate` rejects. Use `document validate` or `document inspect` to check the
normalized input. Existing `connections.json` data is migrated into the typed,
versioned `printers.json` store on first use.

- Pairing rejected: configure the exact HTTPS editor origin, create a fresh
  secret, and ensure browser Local Network Access is permitted.
- `401`: the grant expired or was revoked; pair again.
- Suspected token exposure: run `mb-printer service grant rotate GRANT_ID`; the old token
  is invalid as soon as the one-time replacement token is printed.
- `421`: a non-loopback `Host` was rejected independently of CORS.
- Serial open failure: check device permissions and `--baud`.
- BLE/RFCOMM build failure on Linux: use `--features bluetooth-linux` for the
  vendored D-Bus build; runtime acceptance also requires BlueZ and adapter
  permission. A Linux build using only `bluetooth` needs the system D-Bus
  development package and `pkg-config`. Use portable `bluetooth` on macOS and
  Windows.
- `outcome-unknown` or `cancelled-partial`: inspect the physical printer before
  explicitly deciding whether to retry. Jobs are never replayed automatically.
