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
  pr-shots.sh attach <pr> <before.png> <after.png> <before-label> <after-label>

capture writes build/pr-shots/<name>.png with SLINT_SCALE_FACTOR=1 by default.
attach prepends visible Before/After captions and images to the PR description.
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
        [[ $# -eq 6 ]] || { usage; exit 2; }
        pr=$2
        before=$3
        after=$4
        before_label=$5
        after_label=$6
        [[ "$before" != "$after" ]] || { echo "before and after must differ" >&2; exit 2; }
        [[ -n "$before_label" && -n "$after_label" ]] || {
            echo "labels cannot be empty" >&2
            exit 2
        }
        [[ "$before_label" != *$'\n'* && "$before_label" != *$'\r'* &&
           "$after_label" != *$'\n'* && "$after_label" != *$'\r'* ]] || {
            echo "labels must be single-line" >&2
            exit 2
        }

        before_absolute=
        after_absolute=
        for image in "$before" "$after"; do
            [[ -s "$image" ]] || { echo "image not found or empty: $image" >&2; exit 1; }
            [[ "$image" != *#* ]] || { echo "image path cannot contain #: $image" >&2; exit 2; }
            absolute=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$image")
            [[ "$absolute" != *">"* && "$absolute" != *"<"* &&
               "$absolute" != *$'\n'* && "$absolute" != *$'\r'* ]] || {
                echo "image path contains unsupported Markdown characters: $image" >&2
                exit 2
            }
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
            if [[ "$image" == "$before" ]]; then
                before_absolute=$absolute
            else
                after_absolute=$absolute
            fi
        done
        [[ "$before_absolute" != "$after_absolute" ]] || {
            echo "before and after must differ" >&2
            exit 2
        }

        if ! gh pr edit --help 2>&1 | grep -- '--attach' >/dev/null; then
            echo "a gh version with 'pr edit --attach' is required" >&2
            exit 2
        fi
        if [[ -n "${GITHUB_REPOSITORY:-}" ]]; then
            existing_body=$(gh pr view "$pr" --repo "$GITHUB_REPOSITORY" --json body --jq .body)
        else
            existing_body=$(gh pr view "$pr" --json body --jq .body)
        fi
        body_file=$(mktemp "$SHOT_DIR/pr-body.XXXXXX")
        {
            printf 'Before: %s\n' "$before_label"
            printf '![Before](<%s>)\n\n' "$before_absolute"
            printf 'After: %s\n' "$after_label"
            printf '![After](<%s>)\n' "$after_absolute"
            if [[ -n "$existing_body" ]]; then
                printf '\n%s\n' "$existing_body"
            fi
        } > "$body_file"
        if [[ -n "${GITHUB_REPOSITORY:-}" ]]; then
            gh pr edit "$pr" --repo "$GITHUB_REPOSITORY" \
                --body-file "$body_file" \
                --attach "$before" \
                --attach "$after"
        else
            gh pr edit "$pr" \
                --body-file "$body_file" \
                --attach "$before" \
                --attach "$after"
        fi
        rm -f "$body_file"
        ;;
    *)
        usage
        exit 2
        ;;
esac
