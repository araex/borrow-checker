#!/usr/bin/env bash
# Run the BorrowChecker Android pixel/OCR acceptance flow on emulator-5570.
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
# This Android build resolves temp_dir to the app cache on the supplied AVD.
# The legacy /data/local/tmp copy is also seeded to make the path divergence
# explicit; all assertions read the observed, authoritative file.
STATE_PATH="${BC_STATE_PATH:-/data/user/0/$PACKAGE/cache/borrowchecker/state.json}"
LEGACY_STATE_PATH=/data/local/tmp/borrowchecker/state.json
STATE_DIR=${STATE_PATH%/*}
APP_CACHE_DIR=${STATE_DIR%/*}
LEGACY_STATE_DIR=${LEGACY_STATE_PATH%/*}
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
root_shell "rm -rf $STATE_DIR $LEGACY_STATE_DIR"

printf '==> seed %s and %s\n' "$STATE_PATH" "$LEGACY_STATE_PATH"
APP_UID=$(adb_cmd shell pm list packages -U | tr -d '\r' | awk -v prefix="package:$PACKAGE uid:" 'index($0, prefix) == 1 {print substr($0, length(prefix) + 1)}')
test -n "$APP_UID" || { echo "FAIL could not determine $PACKAGE UID"; exit 1; }
APP_GID=$((APP_UID + 10000))
# pm clear can remove the whole cache parent. mkdir -p as root would otherwise
# create that parent as root:root, which installd rejects on the upgrade.
root_shell "mkdir -p $APP_CACHE_DIR && chown $APP_UID:$APP_GID $APP_CACHE_DIR && chmod 2771 $APP_CACHE_DIR"
python3 - "$SEED_FILE" <<'PY'
import json
import sys

ANA = "11111111-1111-4111-8111-111111111111"
BO = "22222222-2222-4222-8222-222222222222"
TRIP = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
OTHER = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
EXPENSE = "cccccccc-cccc-4ccc-8ccc-cccccccccccc"
EVENT = "dddddddd-dddd-4ddd-8ddd-dddddddddddd"

expense = {
    "id": EXPENSE,
    "ledger_id": TRIP,
    "description": "Lunch",
    "paid_by": ANA,
    "amount": "12.00",
    "currency": "EUR",
    "datetime": "2026-12-25T12:53:00Z",
    "splits": [
        {"entity_id": ANA, "kind": {"Ratio": {"numerator": "1", "denominator": "2"}}},
        {"entity_id": BO, "kind": {"Ratio": {"numerator": "1", "denominator": "2"}}},
    ],
    "split_mode": "Equal",
}
model = {
    "version": 1,
    "entities": [
        {"id": ANA, "display_name": "Ana", "removed": False},
        {"id": BO, "display_name": "Bo", "removed": False},
    ],
    "ledgers": [
        {"id": TRIP, "display_name": "Trip", "participants": [ANA, BO]},
        {"id": OTHER, "display_name": "Other", "participants": [ANA, BO]},
    ],
    "expenses": [expense],
    "settlements": [],
    "last_event": {},
    "session": {
        "screen": "GroupDetail",
        "selected_entity": ANA,
        "current_ledger": TRIP,
        "editing_expense": None,
        "draft": {
            "description": "",
            "amount_text": "",
            "currency": "EUR",
            "datetime_text": "",
            "paid_by": None,
            "split_mode": "Equal",
            "split_among": [],
            "custom": [],
            "error": None,
        },
        "settle": {"from": None, "to": None, "amount_text": "", "error": None},
        "new_ledger": {"name": "", "participants": []},
    },
}
# HistoryEntry.event_type is the dotted domain name. DomainEvent's Serde
# internally-tagged payload uses the Rust variant name (verified in domain.rs).
document = {
    "format_version": 1,
    "version": 1,
    "changes": [],
    "history": [{
        "id": EVENT,
        "event_type": "expense.created",
        "at": "2026-12-25T12:53:00Z",
        "by": ANA,
        "previous": [],
        "payload": {"type": "ExpenseCreated", "payload": {"expense": expense}},
    }],
    "state": model,
}
with open(sys.argv[1], "w") as output:
    json.dump(document, output)
PY

for path in "$STATE_PATH" "$LEGACY_STATE_PATH"; do
    dir=${path%/*}
    adb_cmd shell "su 0 sh -c 'mkdir -p $dir && cat > $path && chmod 777 $dir && chmod 666 $path'" < "$SEED_FILE"
done
# installd validates ownership even for an upgrade. Root-created seed files
# must belong to the app or install -r removes the seeded data directory.
root_shell "chown -R $APP_UID:$APP_GID $STATE_DIR && chown -R $APP_UID:$APP_UID $LEGACY_STATE_DIR"
root_shell "stat -c %n:%u:%g:%a $APP_CACHE_DIR $STATE_DIR $STATE_PATH"

printf '==> install %s\n' "$APK"
adb_cmd install -r "$APK"
printf '==> launch\n'
adb_cmd shell am start -W -n "$PACKAGE/$ACTIVITY"
sleep 2
adb_cmd shell dumpsys window | grep mCurrentFocus | grep "$PACKAGE"

printf '==> acceptance\n'
python3 "$PWD/scripts/e2e_pixels.py" run --state-path "$STATE_PATH" --shots "$SHOTS"
