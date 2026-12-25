# Changelog

All notable changes to MioProxy are documented here. Detailed notes for each
release live in [`docs/releases/`](docs/releases/).

## Unreleased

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
