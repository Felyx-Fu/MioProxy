# Contributing

Thanks for helping improve MioProxy.

## Setup

See the Development section in [README.md](README.md) for prerequisites
and local run commands.

## Before opening a pull request

Run the validation commands from the README (frontend build + UI tests,
Rust fmt/clippy/check/test). CI runs the same checks on every push.

## Guidelines

- Keep changes small and focused; describe behavior changes explicitly.
- Error messages are user-facing: keep the original detail and classify
  failures with the structured `AppError` categories.
- Never commit subscription URLs, node credentials, tokens, or signing keys.
- Release/version changes are done by the maintainer; please do not bump
  versions in feature PRs.
