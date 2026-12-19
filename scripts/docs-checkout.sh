#!/usr/bin/env bash
# Check out the pinned family docs revision into .loam-docs (gitignored), where loam.json
# points. Usage: scripts/docs-checkout.sh
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck disable=SC1091
source .github/loam-docs.env
if [ ! -d .loam-docs/.git ]; then
  git clone --quiet --no-checkout --filter=blob:none "$DOCS_REPO" .loam-docs
fi
git -C .loam-docs fetch --quiet origin "$DOCS_BRANCH"
git -C .loam-docs checkout --quiet --detach "$DOCS_REV"
echo "family docs at $(git -C .loam-docs rev-parse --short HEAD) in .loam-docs"
