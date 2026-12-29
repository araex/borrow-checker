#!/usr/bin/env bash
# Build the debug APK and install it on a connected Android device/emulator.
#
# Prerequisites (see README.md): Android SDK (ANDROID_HOME) with
# platforms;android-35, build-tools;35.0.0 and an NDK, JDK 17+, cargo-ndk,
# and adb on PATH with a device connected (`adb devices`).
#
# Usage:
#   ./scripts/build-and-deploy-android.sh              # build + install on the only connected device
#   ./scripts/build-and-deploy-android.sh -s emulator-5554   # pick a specific device
#   ./scripts/build-and-deploy-android.sh --no-launch  # install but don't start the app
set -euo pipefail

cd "$(dirname "$0")/.."

SERIAL=""
LAUNCH=1
while [ $# -gt 0 ]; do
    case "$1" in
        -s|--serial) SERIAL="${2:?--serial requires a device serial}"; shift 2 ;;
        --no-launch) LAUNCH=0; shift ;;
        -h|--help)
            sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *) echo "error: unknown argument: $1" >&2; exit 1 ;;
    esac
done

if ! command -v adb >/dev/null 2>&1; then
    echo "error: adb not found on PATH." >&2
    echo "fix:  install platform-tools (sdkmanager \"platform-tools\") and add it to PATH," >&2
    echo "      or set ANDROID_HOME and use \$ANDROID_HOME/platform-tools/adb" >&2
    exit 1
fi

# If ANDROID_HOME is set and adb is not on PATH, fall back to the SDK's copy.
if ! command -v adb >/dev/null 2>&1 && [ -n "${ANDROID_HOME:-}" ] && [ -x "$ANDROID_HOME/platform-tools/adb" ]; then
    ADB="$ANDROID_HOME/platform-tools/adb"
else
    ADB=adb
fi

ADB_ARGS=()
if [ -n "$SERIAL" ]; then
    ADB_ARGS=(-s "$SERIAL")
fi

# Require exactly one connected device unless a serial was given.
DEVICE_COUNT=$("$ADB" "${ADB_ARGS[@]}" devices 2>/dev/null | awk 'NR>1 && $2=="device" {count++} END {print count+0}')
if [ "$DEVICE_COUNT" -eq 0 ]; then
    echo "error: no Android device connected (adb devices)." >&2
    "$ADB" devices >&2 || true
    exit 1
elif [ -z "$SERIAL" ] && [ "$DEVICE_COUNT" -gt 1 ]; then
    echo "error: multiple devices connected; pick one with -s <serial>:" >&2
    "$ADB" devices >&2 || true
    exit 1
fi

echo "==> building APK"
./scripts/build-android-apk.sh

APK="$PWD/android/app/build/outputs/apk/debug/app-debug.apk"
if [ ! -f "$APK" ]; then
    echo "error: APK not found after build: $APK" >&2
    exit 1
fi
echo "==> APK: $APK ($(du -h "$APK" | cut -f1))"

PACKAGE=dev.borrowchecker.poc
ACTIVITY=android.app.NativeActivity

echo "==> installing on device"
"$ADB" "${ADB_ARGS[@]}" install -r "$APK"

if [ "$LAUNCH" -eq 1 ]; then
    echo "==> launching $PACKAGE/$ACTIVITY"
    "$ADB" "${ADB_ARGS[@]}" shell am start -W -n "$PACKAGE/$ACTIVITY"
fi

echo "==> done"
