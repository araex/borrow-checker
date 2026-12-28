#!/usr/bin/env bash
# Seed a demo dataset with a real two-head conflict on one expense and print
# how to open it in the app UI. Dev-only: nothing is pushed to any remote.
#
#   ./scripts/demo-conflict.sh [demo-dir]     # seed (default: mktemp dir)
#   ./scripts/demo-conflict.sh [demo-dir] run # seed, then launch the app
set -euo pipefail

cd "$(dirname "$0")/.."

DEMO_DIR="${1:-$(mktemp -d)/borrowchecker-demo-conflict}"
MODE="${2:-}"

cargo run -p borrowchecker-slint --example seed_conflict -- "$DEMO_DIR"

if [ "$MODE" = "run" ]; then
    exec env BORROWCHECKER_CONFIG="$DEMO_DIR/config.json" cargo run -p borrowchecker-slint
else
    cat <<EOF

In the app: open the group "Lisbon trip" → "1 expense needs review" banner
→ "Review conflict" → pick a version → Keep / Revise / Delete → Sync.
Sync before resolving reports the open conflict and does not push;
after resolving, sync pushes the resolution.

To open the app against the demo state now:
  BORROWCHECKER_CONFIG=$DEMO_DIR/config.json cargo run -p borrowchecker-slint
EOF
fi
