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
