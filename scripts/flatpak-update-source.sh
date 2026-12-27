#!/usr/bin/env bash
# Re-pin the Flatpak manifest's git source to a commit (default: HEAD).
# Run before every deploy; switch to a version tag at release time.
set -euo pipefail
cd "$(dirname "$0")/.."

MANIFEST=flathub/io.github.araex.BorrowChecker.yml
SHA=${1:-$(git rev-parse HEAD)}

# sanity: the SHA must exist in this repo
git cat-file -e "$SHA^{commit}"

sed -i "s|^        commit: .*|        commit: $SHA|" "$MANIFEST"
echo "pinned $MANIFEST to $SHA"
