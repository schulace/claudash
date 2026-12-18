#!/usr/bin/env bash
# Run the default typecheck, lint and format checks for the whole repo.
# Called by .githooks/pre-commit and by the install/deploy scripts.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# Rust: fmt, then clippy (which includes the typecheck)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# Web frontend: typecheck, lint, format
(
  cd core/web
  bun x --bun tsc --noEmit
  bun x oxlint --type-aware --deny-warnings .
  bun x --bun prettier --check src mock
)

# OpenClaw adapter: typecheck, lint, format
(
  cd adapters/openclaw
  bun run typecheck
  bun x oxlint --type-aware --deny-warnings .
  bun x prettier --check .
)

# Root docs: format
bun x prettier --check README.md docs decisions.md future_work.md
