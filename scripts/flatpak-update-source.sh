#!/usr/bin/env bash
# Re-pin the Flatpak manifest's git source (default: HEAD).
# Accepts a commit SHA or a tag name: a tag name writes a `tag:` pin,
# anything else resolves to a `commit:` pin. Run before every deploy.
set -euo pipefail
cd "$(dirname "$0")/.."

MANIFEST=flathub/io.github.araex.BorrowChecker.yml
REF=${1:-$(git rev-parse HEAD)}

# sanity: the ref must exist in this repo
git cat-file -e "$REF^{commit}"

if git rev-parse -q --verify "refs/tags/$REF" >/dev/null; then
    sed -i -E "s#^        (commit|tag): .*#        tag: $REF#" "$MANIFEST"
    echo "pinned $MANIFEST to tag $REF"
else
    SHA=$(git rev-parse "$REF^{commit}")
    sed -i -E "s#^        (commit|tag): .*#        commit: $SHA#" "$MANIFEST"
    echo "pinned $MANIFEST to $SHA"
fi
