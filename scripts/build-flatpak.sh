#!/usr/bin/env bash
# Build BorrowChecker as a per-user Flatpak from the COMMITTED tree and install
# it locally. Nothing is pushed or submitted anywhere (pre-release posture).
#
# The local build swaps the manifest's git source for a file:// URL to this
# clone. file:// clones only see COMMITTED state — commit before building.
#
# Usage:
#   ./scripts/build-flatpak.sh                 # file://$PWD at HEAD
#   REPO_URL=https://github.com/araex/borrow-checker.git ./scripts/build-flatpak.sh
set -euo pipefail
cd "$(dirname "$0")/.."

APP_ID=io.github.araex.BorrowChecker
MANIFEST=flathub/$APP_ID.yml
RUNTIME_VERSION=26.08
BUILD_DIR=build/flatpak
LOCAL_MANIFEST=build/flatpak-local.yml
REPO_URL=${REPO_URL:-file://$PWD}

mkdir -p build

# --- toolchain: system flatpak-builder if present, else the Flathub flatpak ---
if command -v flatpak-builder >/dev/null 2>&1; then
    BUILDER=(flatpak-builder)
else
    BUILDER=(flatpak run org.flatpak.Builder)
    flatpak install --user -y flathub org.flatpak.Builder
fi
flatpak remotes --user | grep -qx flathub || \
    flatpak remote-add --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y flathub \
    "org.freedesktop.Sdk//$RUNTIME_VERSION" \
    "org.freedesktop.Platform//$RUNTIME_VERSION" \
    "org.freedesktop.Sdk.Extension.rust-stable//$RUNTIME_VERSION"

# --- local manifest variant: file:// source at HEAD -------------------------
SHA=$(git rev-parse HEAD)
# NOTE: the `- cargo-sources.json` string source resolves relative to the
# manifest file's directory, so the local variant (in build/) needs an
# absolute path.
sed -e "s|^        url: https://github.com/araex/borrow-checker.git|        url: $REPO_URL|" \
    -e "s|^        commit: .*|        commit: $SHA|" \
    -e "s|^        tag: .*|        commit: $SHA|" \
    -e "s|^      - cargo-sources.json|      - $PWD/flathub/cargo-sources.json|" \
    "$MANIFEST" > "$LOCAL_MANIFEST"

# --- build + install per-user ------------------------------------------------
"${BUILDER[@]}" --user --install --force-clean "$BUILD_DIR" "$LOCAL_MANIFEST"

echo
echo "Installed. Run with:"
echo "  flatpak run $APP_ID"
