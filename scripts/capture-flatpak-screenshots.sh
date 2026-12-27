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
TMP=$(mktemp -d)

cleanup() {
    pkill -f "app/$APP_ID" 2>/dev/null || true
    rm -rf "$TMP"
}
trap cleanup EXIT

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

def find(w):
    r = ctypes.c_ulong(); p = ctypes.c_ulong()
    ch = ctypes.POINTER(ctypes.c_ulong)(); n = ctypes.c_uint()
    if not X.XQueryTree(d, w, ctypes.byref(r), ctypes.byref(p), ctypes.byref(ch), ctypes.byref(n)):
        return None
    for i in range(n.value):
        c = ch[i]
        if title in win_name(c):
            return c
        got = find(c)
        if got is not None:
            return got
    return None

for _ in range(30):
    w = find(root)
    if w is not None:
        print(hex(w))
        break
    time.sleep(1)
PY
}

# run_and_shoot <borrowchecker-config-or-empty> <out.png>
run_and_shoot() {
    local config=$1 out=$2 wid
    if [ -n "$config" ]; then
        BORROWCHECKER_CONFIG="$config" flatpak run --nosocket=wayland "$APP_ID" &
    else
        flatpak run --nosocket=wayland "$APP_ID" &
    fi
    wid=$(find_window "BorrowChecker" || true)
    if [ -z "$wid" ]; then
        echo "error: BorrowChecker window did not appear for $out" >&2
        pkill -f "app/$APP_ID" 2>/dev/null || true
        return 1
    fi
    sleep 3   # let the first frames render
    magick import -window "$wid" "$OUT/$out"
    echo "captured $OUT/$out"
    pkill -f "app/$APP_ID" 2>/dev/null || true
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

# 03 — group detail (ledger) of the seeded group
with_screen "GroupDetail" "$TMP/ledger-state.json"
mkconfig "$TMP/ledger-state.json" "$TMP/ledger-config.json"
run_and_shoot "$TMP/ledger-config.json" 03-ledger.png

echo "done — screenshots in $OUT (referenced by the metainfo)"
