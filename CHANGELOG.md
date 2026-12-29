# Changelog

All notable changes to MioProxy are documented here. Detailed notes for each
release live in [`docs/releases/`](docs/releases/).

## v1.0.7 — Complete Log History & Structured Errors Everywhere (2026-12-29)

- Logs page now pulls log history on open, so very early startup entries
  emitted before the UI listener mounts are shown too (deduplicated by
  sequence number, graceful fallback on timeout).
- Internal error migration complete: all remaining `Result<_, String>`
  signatures moved to structured `AppError` in five batches; error
  messages unchanged, no behavior change.
- Frontend tests 142 → 150.

See [`docs/releases/v1.0.7.md`](docs/releases/v1.0.7.md).

## v1.0.6 — Unified Logs & Clearer Errors (2026-12-26)

- App logs unified onto the Logs page: all 27 GUI-process `eprintln!`
  sites now go through one diagnostics entry point, redacted once,
  recorded for the diagnostic bundle, and shown in the UI with a
  `[category]` prefix.
- Structured errors: backend failures are classified into 9 categories
  (config, network, core, permission, subscription, service, update, IO,
  internal); the UI shows a plain-language hint per category while the
  original message is kept for logs and diagnostics.
- Maintenance: split the largest backend modules (`service.rs`,
  `controller.rs`, `config.rs`) into focused submodules, no behavior
  change.
- Frontend tests 138 → 142, Rust tests about 252 → about 260.

See [`docs/releases/v1.0.6.md`](docs/releases/v1.0.6.md).

## v1.0.5 — Performance & More Subscription Protocols (2026-12-25)

- Subscription URI import now also supports Shadowsocks (SIP002 and legacy
  base64, obfs/v2ray-plugin), Trojan, VMess (base64 JSON and URI form),
  AnyTLS, SOCKS5, HTTP(S), Hysteria v1, WireGuard, and Snell links, in
  addition to VLESS, Hysteria2, and TUIC.
- Performance: live-data re-renders are scoped to leaf regions, log updates
  are batched, polling pauses while the window is hidden, and long
  log/connection lists load incrementally.
- Fixed blank connection-page IP fields, stricter log redaction, and
  autostart detection.
- Frontend tests 100 → 138, Rust tests about 200 → about 252.

See [`docs/releases/v1.0.5.md`](docs/releases/v1.0.5.md).

## v1.0.4 — Configurable Latency Testing & Maintenance (2026-12-25)

- Latency testing: configurable test URL and timeout in Settings
  (user setting > proxy-group URL > default `generate_204`, HTTPS only,
  timeout clamped to 1000–10000 ms).
- Cleared leftover merge-conflict markers across the repository and repaired
  the UI test suite; CI now runs frontend and Rust checks on every push.
- Fixed negative-value formatting and latency classification.
- Dependency updates: zip 4.6.1, vitest 5, vite 8.4, and Cargo group updates.

See [`docs/releases/v1.0.4.md`](docs/releases/v1.0.4.md).

## v1.0.3 — Updater Hotfix

See [`docs/releases/v1.0.3.md`](docs/releases/v1.0.3.md).

## v1.0.2 — UI Refresh & Reliability Update

See [`docs/releases/v1.0.2.md`](docs/releases/v1.0.2.md).

## v1.0.1 — Latency Testing & Release Reproducibility

See [`docs/releases/v1.0.1.md`](docs/releases/v1.0.1.md).
