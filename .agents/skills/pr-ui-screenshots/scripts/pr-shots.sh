#!/usr/bin/env bash
# Capture fixture PNGs in ignored build/pr-shots and attach them to a PR.
set -euo pipefail
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel)
cd "$REPO_ROOT"

SHOT_DIR="$PWD/build/pr-shots"

usage() {
    cat <<'EOF'
usage:
  pr-shots.sh capture <fixture.json> <name>
  pr-shots.sh attach <pr> <before.png> <after.png> [label]

capture writes build/pr-shots/<name>.png with SLINT_SCALE_FACTOR=1 by default.
attach appends labeled Before/After images to the PR description via GitHub.
attach uses the current repository unless GITHUB_REPOSITORY is set.
EOF
}

case "${1:-}" in
    capture)
        [[ $# -eq 3 ]] || { usage; exit 2; }
        fixture=$2
        name=$3
        [[ "$name" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || {
            echo "invalid image name: $name" >&2
            exit 2
        }
        if [[ "$fixture" = /* ]]; then
            fixture_path=$fixture
        else
            fixture_path="$PWD/slint/tests/fixtures/$fixture"
        fi
        [[ -f "$fixture_path" ]] || { echo "fixture not found: $fixture_path" >&2; exit 1; }

        relative="build/pr-shots/$name.png"
        git check-ignore -q "$relative" || {
            echo "refusing unignored output: $relative" >&2
            exit 1
        }
        output="$SHOT_DIR/$name.png"
        mkdir -p "$SHOT_DIR"
        rm -f "$output"
        SLINT_SCALE_FACTOR="${SLINT_SCALE_FACTOR:-1}" \
            cargo run --quiet -p borrowchecker-slint --example capture_fixture -- \
            "$fixture_path" "$output"
        printf '%s\n' "$output"
        ;;
    attach)
        [[ $# -ge 4 && $# -le 5 ]] || { usage; exit 2; }
        pr=$2
        before=$3
        after=$4
        label=${5:-screen}
        [[ "$before" != "$after" ]] || { echo "before and after must differ" >&2; exit 2; }
        [[ "$label" != *#* ]] || { echo "label cannot contain #" >&2; exit 2; }

        for image in "$before" "$after"; do
            [[ -s "$image" ]] || { echo "image not found or empty: $image" >&2; exit 1; }
            [[ "$image" != *#* ]] || { echo "image path cannot contain #: $image" >&2; exit 2; }
            absolute=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$image")
            case "$absolute" in
                "$PWD"/*)
                    relative=${absolute#"$PWD"/}
                    if git ls-files --error-unmatch "$relative" >/dev/null 2>&1; then
                        echo "refusing tracked image: $relative" >&2
                        exit 1
                    fi
                    ;;
            esac
            case "$absolute" in
                "$SHOT_DIR"/*.png)
                    relative=${absolute#"$PWD"/}
                    git check-ignore -q "$relative" || {
                        echo "refusing unignored image: $relative" >&2
                        exit 1
                    }
                    ;;
                *)
                    echo "image must be an ignored PNG in build/pr-shots: $image" >&2
                    exit 1
                    ;;
            esac
        done

        if ! gh pr edit --help 2>&1 | grep -- '--attach' >/dev/null; then
            echo "a gh version with 'pr edit --attach' is required" >&2
            exit 2
        fi
        if [[ -n "${GITHUB_REPOSITORY:-}" ]]; then
            gh pr edit "$pr" --repo "$GITHUB_REPOSITORY" \
                --attach "$before#Before: $label" \
                --attach "$after#After: $label"
        else
            gh pr edit "$pr" \
                --attach "$before#Before: $label" \
                --attach "$after#After: $label"
        fi
        ;;
    *)
        usage
        exit 2
        ;;
esac
