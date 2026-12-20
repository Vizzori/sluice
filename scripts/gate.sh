#!/usr/bin/env bash
# The quality gate. `bash scripts/gate.sh` runs every step and stops at the first red one, because
# what a later step says means nothing while an earlier one fails. CI runs the same steps, each by
# its name, so there is one spelling of what "green" is.
set -euo pipefail
cd "$(dirname "$0")/.."

fmt() { cargo fmt --all --check; }
clippy() { cargo clippy --locked --workspace --all-targets -- -D warnings; }
unit() {
  # On its own first: built together with the suite, sluice gets crate features it did not ask for.
  cargo build --locked -p sluice
  cargo test --locked --workspace --exclude sluice-acceptance --all-targets
  cargo test --locked -p sluice-acceptance --lib
}
acceptance() {
  cargo build --locked -p sluice
  cargo test --locked -p sluice-acceptance --test acceptance
}

case "${1:-all}" in
  all) for step in fmt clippy unit acceptance; do echo "── $step"; "$step"; done ;;
  fmt | clippy | unit | acceptance) "$1" ;;
  *) echo "usage: bash scripts/gate.sh [fmt|clippy|unit|acceptance]" >&2; exit 2 ;;
esac
