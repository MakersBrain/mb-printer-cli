<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
# Changelog

This project follows Semantic Versioning. The loopback API is independently
versioned by its `/v1` path; breaking API or document changes require a new
versioned path and a migration note.

## Unreleased

- Add owner-only, redacted persistent SNMP configuration and saved-printer
  firmware inspection.
- Add allowlisted, no-retry SNMP property writes with read-back verification.
- Version 3 label documents are no longer read: the document commands and
  `print` reject them with "Version 3 label documents are no longer
  supported." v4 and v5 documents are read as before.
- An ellipse's outline prints as mb-studio's canvas shows it: an unfilled
  ellipse, and a filled one with an outline colour, print an outline as wide
  as its `strokeWidth` all round, where they printed a few dots of it or
  none. The v5 corpus's round label, a 38 mm ring 0.8 mm wide around a word,
  prints 8,591 dots on the M03 where it printed 2,991. Only labels with such
  an ellipse print different bytes. The `mb-studio-sdk` pin moves from
  fbdec94 to 8270e78, past its ellipse outline fix.
- A label with a placed SVG can no longer make the CLI read a local file: an
  image inside the SVG is drawn only from a data URL, and one that names a
  file draws nothing. A crafted web font can no longer exhaust memory: a WOFF
  or WOFF2 face whose headers claim more than a decoded resource may take is
  refused with "decoded face is too large" before it is decompressed. Other
  labels print the same bytes, and no plan record changes. The
  `mb-studio-sdk` pin moves from 8270e78 to 040947a, past these two fixes.
- Code 39 barcodes now scan. The Studio SDK's Code 39 table drew `*`, the
  start and stop character, as `%`, and `$`, `/`, `+` and `%` as other
  characters, so every Code 39 started and stopped with `%` and no scanner
  read one. Every Code 39 now starts and stops with `*`: zbar reads the v5
  corpus's `MB-42` from `document render` at 203 and 300 dpi, where it read
  it at neither. A Code 39 keeps its width; only the bars of its first and
  last character, and of any `$`, `/`, `+` or `%`, move. Code 39 data that
  holds `*` is refused with "invalid barcode data: unsupported Code 39
  character * (the start and stop character)", where it printed. Of this
  fix, only labels with a Code 39 print different bytes. The `mb-studio-sdk`
  pin moves from
  040947a to 933582d, the merge of MakersBrain/mb-studio-sdk#54.
- A rotated element prints whole. The renderer turned a rotated element from
  a layer the size of the label, so whatever its unturned box held past the
  label's edge was lost: a diagonal line 0.3 mm wide across a 12 by 12 mm
  box at (2, 2) mm printed 374 dots at 203 dpi, its top-left end cut, and
  now prints 390, its end where mb-studio's canvas shows it. A wide outline
  keeps the ends and corners its turn cut, and a turned element's pixels
  count against the render's limits by its own layer, not the whole label.
  A turned element much larger than the label, on a page of more than about
  50 million dots, is now refused with "canvas is too large", where it
  printed with its corners blank. This comes with the same pin move, from MakersBrain/mb-studio-sdk#47. No
  label of the v5 corpus prints different bytes for it.

## 0.1.0

- Initial Rust CLI, SDK renderer and protocol-plan integration.
- Authenticated dual-stack loopback API with origin-bound pairing, persistent
  self-service grants, durable idempotent jobs, SSE and safe cancellation.
- File, TCP, configured serial and RFCOMM transports, with feature-gated USB
  and BLE discovery, status and print execution.
- Canonical SDK rendering, validation, PNG/PDF/SVG export, v3 migration,
  deterministic captures and typed configuration defaults.
- Pure-Rust exact-geometry La Poste PDF normalization, occupied-slot
  extraction, one-based slot selection, export and printing.
- Private split-APK/ADB asset inventory with strict credential and paid-content
  filtering and persistent `.mb-assets` round trips.
- Brother raster/IPP status, media and Wi-Fi command support plus mockable
  hardware boundaries.
- Authenticated OpenAPI 3.1 contract, CORS/PNA enforcement, release checksums,
  CycloneDX SBOMs and multi-platform feature-complete builds.
- Rust 1.92 minimum toolchain aligned with the SDK deterministic PDF renderer.
