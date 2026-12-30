#!/usr/bin/env bash
# Fail-fast version gate for releases: the tag must match every version
# source in the repo. Run by .github/workflows/release.yml on tag push.
#
# Usage: ./scripts/check-release-version.sh vX.Y.Z
#
# Checks (any mismatch fails the release before artifacts are built):
#   1. tag format is vX.Y.Z
#   2. every workspace member crate version == tag version
#   3. newest (first) metainfo <release> version == tag version
#   4. android versionName == tag version
# versionCode is intentionally NOT checked — it is a manual, always-
# increasing integer bumped in the release PR (see docs/RELEASING.md).
set -euo pipefail
cd "$(dirname "$0")/.."

TAG="${1:?usage: check-release-version.sh vX.Y.Z}"
FAIL=0

note()  { printf '  %s\n' "$*"; }
fail()  { printf 'MISMATCH: %s\n' "$*" >&2; FAIL=1; }

if [[ ! "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "error: tag '$TAG' is not of the form vX.Y.Z" >&2
    exit 1
fi
VERSION="${TAG#v}"
echo "==> gating release $TAG (version $VERSION)"

# --- 2. workspace member crates -------------------------------------------
MEMBERS=$(sed -n 's/^members = \[\(.*\)\]/\1/p' Cargo.toml | tr -d '"' | tr ',' ' ')
if [ -z "$MEMBERS" ]; then
    echo "error: no workspace members found in Cargo.toml" >&2
    exit 1
fi
for m in $MEMBERS; do
    v=$(sed -n 's/^version = "\(.*\)"/\1/p' "$m/Cargo.toml" | head -1)
    if [ "$v" = "$VERSION" ]; then
        note "ok   $m/Cargo.toml = $v"
    else
        fail "$m/Cargo.toml version is '$v', expected '$VERSION'"
    fi
done

# --- 3. metainfo newest release (first <release> entry) --------------------
META=flathub/io.github.araex.BorrowChecker.metainfo.xml
v=$(grep -o '<release version="[^"]*"' "$META" | head -1 | sed 's/.*version="\([^"]*\)"/\1/')
if [ "$v" = "$VERSION" ]; then
    note "ok   metainfo newest release = $v"
else
    fail "metainfo newest <release> is '$v', expected '$VERSION' (add the new entry as the FIRST <release> in $META)"
fi

# --- 4. android versionName -------------------------------------------------
v=$(grep -m1 'versionName' android/app/build.gradle | sed 's/.*versionName "\([^"]*\)".*/\1/')
if [ "$v" = "$VERSION" ]; then
    note "ok   android versionName = $v"
else
    fail "android versionName is '$v', expected '$VERSION' (bump it in android/app/build.gradle, together with versionCode)"
fi

if [ "$FAIL" -ne 0 ]; then
    echo "error: version gate failed for $TAG — fix the mismatches in the release PR, then re-tag" >&2
    exit 1
fi
echo "==> version gate passed for $TAG"
