#!/usr/bin/env bash
# Capture the Flathub store screenshots (flathub/screenshots/*.png) from the
# locally installed flatpak (run scripts/build-flatpak.sh first). Needs a
# display; forces X11/XWayland so the window is capturable via ImageMagick.
#
# Seeding: flathub/screenshots/seed-state.json is a hand-maintained demo ledger
# in the real on-disk format (produced once through the actual storage stack).
# The app is pointed at it via BORROWCHECKER_CONFIG.
set -euo pipefail
cd "$(dirname "$0")/.."

APP_ID=io.github.araex.BorrowChecker
OUT=flathub/screenshots
SEED=$OUT/seed-state.json
# The sandboxed app can only see ~/.var/app/<app-id>/ (not host /tmp), so the
# seed config/state must live there for BORROWCHECKER_CONFIG to resolve.
APPDIR="$HOME/.var/app/$APP_ID"
TMP="$APPDIR/.screenshot-seed"
mkdir -p "$TMP"

APP_PGID=
kill_app() {
    # kill the flatpak run process group, plus the sandboxed app itself: bwrap
    # escapes the process group, so also match the exact process name
    # (pkill -x is safe — never pkill -f with the app id, it would match this
    # script's own argv)
    if [ -n "$APP_PGID" ]; then
        kill -TERM -- "-$APP_PGID" 2>/dev/null || true
        APP_PGID=
    fi
    pkill -x borrowchecker 2>/dev/null || true
}

cleanup() {
    kill_app
    rm -rf "$TMP"
}
trap cleanup EXIT
# shellcheck disable=SC2034  (TMP is used via the functions below)

# Print the X11 window id of the window whose title contains $1 (polls ~30s).
find_window() {
    python3 - "$1" <<'PY'
import ctypes, sys, time

title = sys.argv[1]
X = ctypes.CDLL("libX11.so.6")
X.XOpenDisplay.restype = ctypes.c_void_p
X.XOpenDisplay.argtypes = [ctypes.c_char_p]
X.XDefaultRootWindow.restype = ctypes.c_ulong
X.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
X.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                         ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong),
                         ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)), ctypes.POINTER(ctypes.c_uint)]
X.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_char_p)]
X.XFree.argtypes = [ctypes.c_void_p]

d = X.XOpenDisplay(None)
if not d:
    sys.exit(1)
root = X.XDefaultRootWindow(d)

def win_name(w):
    p = ctypes.c_char_p()
    if X.XFetchName(d, w, ctypes.byref(p)) and p.value:
        s = p.value.decode(errors="replace")
        X.XFree(p)
        return s
    return ""

best = [None, -1]  # (window, depth) — deepest match = the client, not the WM frame
def walk_depth(w, depth):
    r = ctypes.c_ulong(); p = ctypes.c_ulong()
    ch = ctypes.POINTER(ctypes.c_ulong)(); n = ctypes.c_uint()
    if not X.XQueryTree(d, w, ctypes.byref(r), ctypes.byref(p), ctypes.byref(ch), ctypes.byref(n)):
        return
    for i in range(n.value):
        c = ch[i]
        if title in win_name(c) and depth > best[1]:
            best[0] = c; best[1] = depth
        walk_depth(c, depth + 1)

for _ in range(30):
    best = [None, -1]
    walk_depth(root, 0)
    if best[0] is not None:
        print(hex(best[0]))
        break
    time.sleep(1)
PY
}

# run_and_shoot <borrowchecker-config-or-empty> <out.png>
run_and_shoot() {
    local config=$1 out=$2 wid
    # Force X11 (XWayland) so the window is capturable via ImageMagick: grant
    # the x11 socket explicitly (flatpak then sets DISPLAY and mounts
    # /tmp/.X11-unix inside the sandbox) and drop the wayland socket.
    # NOTE: the sandbox drops non-allowlisted env vars, so BORROWCHECKER_CONFIG
    # must be passed explicitly with --env.
    if [ -n "$config" ]; then
        setsid flatpak run --socket=x11 --nosocket=wayland --unset-env=WAYLAND_DISPLAY \
            --env="BORROWCHECKER_CONFIG=$config" "$APP_ID" &
    else
        setsid flatpak run --socket=x11 --nosocket=wayland \
            --unset-env=WAYLAND_DISPLAY "$APP_ID" &
    fi
    APP_PGID=$!
    wid=$(find_window "BorrowChecker" || true)
    if [ -z "$wid" ]; then
        echo "error: BorrowChecker window did not appear for $out" >&2
        kill_app
        return 1
    fi
    sleep 3   # let the first frames render
    magick import -window "$wid" "$OUT/$out"
    echo "captured $OUT/$out"
    kill_app
    sleep 1
}

# with_screen <screen> <out-state.json>: copy of the seed with session.screen set
with_screen() {
    python3 - "$SEED" "$1" "$2" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
d["session"]["screen"] = sys.argv[2]
json.dump(d, open(sys.argv[3], "w"), indent=2)
PY
}

mkconfig() { # <state.json> <out-config.json>
    printf '{"backend":"json","backend_config":{"path":"%s"}}' "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")" > "$2"
}

mkdir -p "$OUT"

# 01 — first run: backend setup screen (config path deliberately missing)
run_and_shoot "$TMP/nonexistent-config.json" 01-setup.png

# 02 — groups/home with the seeded demo ledger
cp "$SEED" "$TMP/home-state.json"
mkconfig "$TMP/home-state.json" "$TMP/home-config.json"
run_and_shoot "$TMP/home-config.json" 02-home.png

# 03 — new-group form (session.screen is patched in the seed)
with_screen "GroupNew" "$TMP/newgroup-state.json"
mkconfig "$TMP/newgroup-state.json" "$TMP/newgroup-config.json"
run_and_shoot "$TMP/newgroup-config.json" 03-new-group.png

echo "done — screenshots in $OUT (referenced by the metainfo)"
