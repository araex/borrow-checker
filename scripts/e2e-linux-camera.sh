#!/usr/bin/env bash
# Linux end-to-end test: a FAKE CAMERA displays a backend-invitation QR code
# and the REAL app binary scans it through its real GStreamer pipewiresrc
# capture path and imports the backend (spec: features.md "QR onboarding",
# user-flows.md flow 9 `config.imported`).
#
# What runs, end to end:
#   1. A QR code encoding a compact v2 invitation payload
#      (BC2{"b":"git","url":"https://…","token":"…"}, slint/src/invitation.rs)
#      is rendered to a 640x480 PNG.
#   2. A fake camera publishes that image into the session PipeWire daemon as
#      a Video/Source node (GStreamer pipewiresink fed by imagefreeze).
#   3. The real app binary runs with BORROWCHECKER_CAMERA_DIRECT=1 (skips the
#      XDG Camera portal) and BORROWCHECKER_CAMERA_NODE=<node> so its
#      pipewiresrc connects straight to the fake camera node; frames flow
#      through the app's real pipeline (pipewiresrc → videoconvert → GRAY8 →
#      appsink, slint/src/scan/camera_desktop/linux.rs).
#   4. scripts/e2e_linux_camera_drive.py presses "Scan invite QR code" via
#      AT-SPI; the app decodes the QR from the camera frames, runs the real
#      invitation decode + staged open, writes the app-state config.json and
#      leaves backend-setup for the post-import identity screen. (Slint's
#      accesskit_unix adapter only joins the AT-SPI bus in screen-reader mode,
#      so the script temporarily sets org.a11y.Status.IsEnabled=true around
#      the app run and restores the original value on exit.)
#
# Tradeoffs (documented, deliberate):
#   * v4l2loopback is unavailable on the test machine (no kernel module, no
#     root), so the fake camera is a PipeWire-native GStreamer source instead
#     of a /dev/videoN device. The app's capture path under test — pipewiresrc
#     → videoconvert → GRAY8 → appsink → QR decode — is identical either way;
#     only the node's origin differs (stream node vs v4l2 monitor node).
#   * The invitation codec only carries git HTTPS remotes, and opening a FRESH
#     git backend publishes the dataset manifest to the remote (network). To
#     keep the run offline and deterministic, the device-local repo dir is
#     pre-seeded with a manifest-only dataset bound to the same HTTPS URL via
#     slint/examples/e2e_camera_seed.rs (real GitStorage::open +
#     initialize_dataset over a loopback local remote + journal binding), so
#     the import reopens an established cached store offline. Everything after
#     the seed — camera, capture, decode, invitation codec, staged open,
#     app-state write, UI — is the real app.
#   * pipewiresink exits when a consumer disconnects, so the feeder runs under
#     a restart loop; the node name is stable across restarts.
#
# Requirements: cargo, qrencode, ffmpeg, gst-launch-1.0 with the pipewire
# plugin, wpctl, python3 with gi + the Atspi typelib, and a graphical session
# (DISPLAY or WAYLAND_DISPLAY) with PipeWire running.
#
# Env knobs: BC_E2E_URL (invitation URL), BC_E2E_KEEP_TMP=1 (keep the temp
# dir for debugging).
set -euo pipefail

cd "$(dirname "$0")/.."
REPO_ROOT="$PWD"

URL="${BC_E2E_URL:-https://e2e.invalid/bc/e2e.git}"
TOKEN="e2e-token"
PAYLOAD="BC2{\"b\":\"git\",\"url\":\"$URL\",\"token\":\"$TOKEN\"}"
NODE_NAME="bc-e2e-cam-$$"
NODE_DESC="BC-E2E-FakeCamera-$$"
TMP="$(mktemp -d /tmp/bc-e2e-linux-camera.XXXXXX)"
APP_PID=""
FEEDER_PID=""
ORIG_A11Y_ENABLED=""

log() { printf '==> %s\n' "$*"; }

# Slint's Linux accessibility adapter (accesskit_unix) only connects to the
# AT-SPI bus while org.a11y.Status.IsEnabled is true (screen-reader mode) and
# samples it at startup, so the AT-SPI UI driver needs it set BEFORE the app
# launches. The original value is restored on exit.
a11y_status_set() {
    gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus \
        --method org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled "<$1>" >/dev/null 2>&1
}

cleanup() {
    set +e
    if [ -n "$APP_PID" ]; then kill "$APP_PID" 2>/dev/null; fi
    if [ -n "$FEEDER_PID" ]; then kill "$FEEDER_PID" 2>/dev/null; fi
    # Feeder gst-launch instances (the restart loop respawns them).
    pkill -f "$NODE_NAME" 2>/dev/null
    if [ -n "$ORIG_A11Y_ENABLED" ]; then
        a11y_status_set "$ORIG_A11Y_ENABLED"
    fi
    if [ "${BC_E2E_KEEP_TMP:-0}" = "1" ]; then
        log "keeping temp dir $TMP (BC_E2E_KEEP_TMP=1)"
    else
        rm -rf "$TMP"
    fi
}
trap cleanup EXIT

for tool in cargo qrencode ffmpeg gst-launch-1.0 wpctl python3 sha256sum gdbus; do
    command -v "$tool" >/dev/null || { echo "FAIL: missing required tool: $tool"; exit 1; }
done
gst-inspect-1.0 pipewiresink >/dev/null 2>&1 || { echo "FAIL: gst pipewiresink plugin missing"; exit 1; }
gst-inspect-1.0 pipewiresrc >/dev/null 2>&1 || { echo "FAIL: gst pipewiresrc plugin missing"; exit 1; }
gst-inspect-1.0 imagefreeze >/dev/null 2>&1 || { echo "FAIL: gst imagefreeze plugin missing"; exit 1; }
python3 - <<'PY' || { echo "FAIL: python3 gi/Atspi unavailable (need python-gobject + at-spi2-core)"; exit 1; }
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
PY
if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    echo "FAIL: no DISPLAY/WAYLAND_DISPLAY; the real app needs a graphical session"
    exit 1
fi
wpctl status >/dev/null 2>&1 || { echo "FAIL: no session PipeWire (wpctl status failed)"; exit 1; }

# App isolation: everything the app reads/writes lives under $TMP.
# BORROWCHECKER_CONFIG also selects the file secret store (no OS keyring).
export BORROWCHECKER_CONFIG="$TMP/config.json"
export XDG_CONFIG_HOME="$TMP/xdg-config"
export XDG_DATA_HOME="$TMP/xdg-data"
export BORROWCHECKER_SECRET_STORE=file
export BORROWCHECKER_LOG=debug
export BORROWCHECKER_LOG_FILE="$TMP/app.log"
export BORROWCHECKER_CAMERA_DIRECT=1
export BORROWCHECKER_CAMERA_NODE="$NODE_NAME"

log "building the app and the seed helper"
cargo build -p borrowchecker-slint --bin borrowchecker --example e2e_camera_seed

log "seeding the device-local repo dir (offline, manifest-only dataset)"
URL_SHA="$(printf %s "$URL" | sha256sum | cut -c1-16)"
REPO_DIR="$XDG_DATA_HOME/borrowchecker/repos/$URL_SHA"
mkdir -p "$XDG_DATA_HOME/borrowchecker/repos"
"$REPO_ROOT/target/debug/examples/e2e_camera_seed" "$REPO_DIR" "$TMP/remote.git" "$URL"

log "rendering the invitation QR ($URL)"
qrencode -l M -m 4 -s 10 -o "$TMP/qr_raw.png" "$PAYLOAD"
ffmpeg -y -loglevel error -i "$TMP/qr_raw.png" \
    -vf "scale=640:480:force_original_aspect_ratio=decrease,pad=640:480:(ow-iw)/2:(oh-ih)/2:color=white" \
    -frames:v 1 "$TMP/qr.png"

log "starting the fake camera (PipeWire node $NODE_NAME)"
# pipewiresink exits when a consumer disconnects; the loop respawns it. The
# node name is stable, so BORROWCHECKER_CAMERA_NODE keeps resolving.
(
    while true; do
        gst-launch-1.0 -q \
            multifilesrc location="$TMP/qr.png" ! pngdec ! imagefreeze \
            ! video/x-raw,framerate=5/1 ! videoconvert \
            ! video/x-raw,format=BGRx,width=640,height=480 \
            ! pipewiresink client-name=bc-e2e-camera \
            stream-properties="m,media.class=(string)Video/Source,media.role=(string)Camera,node.name=(string)$NODE_NAME,node.description=(string)$NODE_DESC" \
            >>"$TMP/feeder.log" 2>&1 || true
        sleep 0.2
    done
) &
FEEDER_PID=$!

wait_for_node() {
    for _ in $(seq 1 75); do
        if wpctl status 2>/dev/null | grep -q "$NODE_DESC"; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}

if ! wait_for_node; then
    echo "FAIL: fake camera node $NODE_DESC never appeared in PipeWire"
    tail -5 "$TMP/feeder.log" || true
    exit 1
fi
log "fake camera node is live; probing the app's capture path"

# Probe the exact capture shape the app uses (pipewiresrc → videoconvert →
# GRAY8 640x480). Fatal: if this cannot capture, the app cannot either.
# The probe's disconnect kills the feeder instance; the loop revives it.
probe_ok=0
for attempt in 1 2; do
    if timeout 30 gst-launch-1.0 -q \
        pipewiresrc target-object="$NODE_NAME" client-name=bc-e2e-probe num-buffers=2 \
        ! videoconvert ! video/x-raw,format=GRAY8,width=640,height=480 ! fakesink \
        >>"$TMP/probe.log" 2>&1; then
        probe_ok=1
        break
    fi
    log "probe attempt $attempt failed; waiting for the feeder to respawn"
    wait_for_node || true
done
if [ "$probe_ok" != "1" ]; then
    echo "FAIL: could not capture frames from the fake camera"
    tail -5 "$TMP/probe.log" || true
    exit 1
fi
wait_for_node || { echo "FAIL: fake camera node did not come back after the probe"; exit 1; }
log "capture probe OK"

log "launching the real app (direct camera mode, node $NODE_NAME)"
# Enable AT-SPI (screen-reader mode) BEFORE the app starts so its
# accessibility adapter registers on the bus; restored on exit.
ORIG_A11Y_ENABLED="$(gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus \
    --method org.freedesktop.DBus.Properties.Get org.a11y.Status IsEnabled 2>/dev/null \
    | grep -oE 'true|false' | head -1)"
ORIG_A11Y_ENABLED="${ORIG_A11Y_ENABLED:-false}"
a11y_status_set true
"$REPO_ROOT/target/debug/borrowchecker" >>"$TMP/app.stdout.log" 2>&1 &
APP_PID=$!

log "driving the UI via AT-SPI"
if ! python3 "$REPO_ROOT/scripts/e2e_linux_camera_drive.py" \
    "$BORROWCHECKER_CONFIG" "$URL" "$BORROWCHECKER_LOG_FILE" \
    --tree-out "$TMP/a11y-tree.txt"; then
    echo "FAIL: UI drive reported a failure; app log tail:"
    tail -20 "$BORROWCHECKER_LOG_FILE" || true
    exit 1
fi

log "verifying the imported app-state"
python3 - "$BORROWCHECKER_CONFIG" "$URL" <<'PY'
import json, sys
path, url = sys.argv[1], sys.argv[2]
value = json.load(open(path))
assert value["backend"] == "git", value
cfg = value["backend_config"]
assert cfg["remote_url"] == url, cfg
print(f"app-state OK: backend=git remote_url={cfg['remote_url']} repo_dir={cfg['repo_dir']}")
PY

echo
echo "E2E LINUX CAMERA: PASS"
echo "--- key app log lines ---"
grep -E "no local config|Starting camera|backend opened|camera pipeline" "$BORROWCHECKER_LOG_FILE" || true
echo "--- app-state config ---"
cat "$BORROWCHECKER_CONFIG"
