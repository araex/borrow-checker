#!/usr/bin/env bash
# Run the BorrowChecker Android pixel/OCR acceptance flow on emulator-5570.
#
# STALENESS NOTE (2026-12 docs pass): this harness predates storage format v4
# and the group/member rename. The seed below is now generated through the real
# Storage::commit path by slint/examples/e2e_seed.rs (format v4, fixed UUIDs,
# verified via the app's cold-start load), and a backend app-state config.json
# is seeded so the app opens the JSON backend directly instead of booting to
# backend-setup. scripts/e2e_pixels.py reads state through that example's
# `dump` subcommand. The pixel/OCR coordinates and the dispute/management
# steps (h, j-p) are UNVERIFIED against the current UI and partly encode the
# retired entity/ledger model — see the header of scripts/e2e_pixels.py.
set -euo pipefail

cd "$(dirname "$0")/.."
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
ADB="$ANDROID_HOME/platform-tools/adb"
export ADB
SERIAL=emulator-5570
PACKAGE=dev.borrowchecker.poc
ACTIVITY=android.app.NativeActivity
APK="$PWD/android/app/build/outputs/apk/debug/app-debug.apk"
SHOTS="$PWD/docs/e2e-shots"
# The app-state config points explicitly at this state file, so the state
# location does not depend on the app's env resolution. On the supplied AVD
# the app's temp_dir resolves to the app cache (observed with the format-1
# harness); the config itself is seeded at both candidate locations below.
STATE_PATH="${BC_STATE_PATH:-/data/user/0/$PACKAGE/cache/borrowchecker/state.json}"
STATE_DIR=${STATE_PATH%/*}
APP_CACHE_DIR=${STATE_DIR%/*}
# Candidate app_state_path() locations on device: temp_dir fallback (app cache
# on the supplied AVD) and the /data/local/tmp fallback.
CONFIG_PATHS=("$APP_CACHE_DIR/borrowchecker/config.json" "/data/local/tmp/borrowchecker/config.json")
export BC_TEMP_DIR="$SHOTS"
mkdir -p "$SHOTS"
rm -f "$SHOTS"/*.png "$SHOTS/e2e-log.txt"
SEED_FILE="$SHOTS/.seed.json"
trap 'rm -f "$SEED_FILE"' EXIT
exec > >(tee "$SHOTS/e2e-log.txt") 2>&1

adb_cmd() {
    "$ADB" -s "$SERIAL" "$@"
}

root_shell() {
    local command=$1
    adb_cmd shell "su 0 sh -c '$command'"
}

printf '==> emulator %s\n' "$SERIAL"
test "$(adb_cmd shell getprop sys.boot_completed | tr -d '\r')" = 1
adb_cmd shell wm size
adb_cmd shell wm density
adb_cmd shell su 0 id

test -f "$APK" || { echo "FAIL APK missing: $APK"; exit 1; }
printf '==> clean\n'
adb_cmd shell am force-stop "$PACKAGE" || true
adb_cmd shell pm clear "$PACKAGE" || true
root_shell "rm -rf $STATE_DIR /data/local/tmp/borrowchecker"

printf '==> build seed generator\n'
# Built once here so the pixel script's per-read `cargo run --example
# e2e_seed -- dump` invocations are instant.
cargo build --example e2e_seed

printf '==> seed %s (format v4) and app-state config\n' "$STATE_PATH"
APP_UID=$(adb_cmd shell pm list packages -U | tr -d '\r' | awk -v prefix="package:$PACKAGE uid:" 'index($0, prefix) == 1 {print substr($0, length(prefix) + 1)}')
test -n "$APP_UID" || { echo "FAIL could not determine $PACKAGE UID"; exit 1; }
APP_GID=$((APP_UID + 10000))
# pm clear can remove the whole cache parent. mkdir -p as root would otherwise
# create that parent as root:root, which installd rejects on the upgrade.
root_shell "mkdir -p $APP_CACHE_DIR && chown $APP_UID:$APP_GID $APP_CACHE_DIR && chmod 2771 $APP_CACHE_DIR"
# Generate the seed through the real commit path (fixed UUIDs matching
# e2e_pixels.py); the generator verifies it via the app's cold-start load and
# fails loudly if the document does not materialize the expected model.
cargo run --quiet --example e2e_seed -- gen "$SEED_FILE"

# Backend selection: missing/invalid app-state boots the app to backend-setup.
# Seed a JSON-backend config pointing explicitly at the state file above, at
# both candidate app_state_path() locations (identical content).
CONFIG_JSON=$(printf '{"backend":"json","backend_config":{"path":"%s"}}' "$STATE_PATH")
for config_path in "${CONFIG_PATHS[@]}"; do
    adb_cmd shell "su 0 sh -c 'mkdir -p ${config_path%/*} && cat > $config_path && chmod 777 ${config_path%/*} && chmod 666 $config_path'" <<< "$CONFIG_JSON"
done
adb_cmd shell "su 0 sh -c 'mkdir -p $STATE_DIR && cat > $STATE_PATH && chmod 777 $STATE_DIR && chmod 666 $STATE_PATH'" < "$SEED_FILE"
# installd validates ownership even for an upgrade. Root-created seed files
# must belong to the app or install -r removes the seeded data directory.
root_shell "chown -R $APP_UID:$APP_GID $STATE_DIR"
for config_path in "${CONFIG_PATHS[@]}"; do
    root_shell "chown -R $APP_UID:$APP_UID ${config_path%/*}"
done
root_shell "stat -c %n:%u:%g:%a $APP_CACHE_DIR $STATE_DIR $STATE_PATH"

printf '==> install %s\n' "$APK"
adb_cmd install -r "$APK"
printf '==> launch\n'
adb_cmd shell am start -W -n "$PACKAGE/$ACTIVITY"
sleep 2
adb_cmd shell dumpsys window | grep mCurrentFocus | grep "$PACKAGE"

printf '==> acceptance\n'
python3 "$PWD/scripts/e2e_pixels.py" run --state-path "$STATE_PATH" --shots "$SHOTS"
