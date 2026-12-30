#!/usr/bin/env bash
# Build the APK for the Slint app: debug by default, release profile via
# BUILD_TYPE=release. Release APKs are signed when ANDROID_KEYSTORE_PATH
# (plus the password/alias env vars) is set — see android/app/build.gradle
# and docs/RELEASING.md; without them the release APK is unsigned.
#
# Prerequisites (see README.md):
#   - Android SDK at ANDROID_HOME with platforms;android-35, build-tools;35.0.0
#     and one NDK installed (ANDROID_NDK_ROOT, or auto-detected from ANDROID_HOME/ndk/*)
#   - JDK 17+
#   - cargo-ndk:  cargo install cargo-ndk --root "$HOME/.local"   # ~/.local/bin is on PATH
#
# Usage: ./scripts/build-android-apk.sh
#        BUILD_TYPE=release ./scripts/build-android-apk.sh
set -euo pipefail

cd "$(dirname "$0")/.."

BUILD_TYPE="${BUILD_TYPE:-debug}"
if [ "$BUILD_TYPE" != debug ] && [ "$BUILD_TYPE" != release ]; then
    echo "error: BUILD_TYPE must be 'debug' or 'release' (got '$BUILD_TYPE')." >&2
    exit 1
fi

if ! cargo ndk --version >/dev/null 2>&1; then
    echo "error: cargo-ndk is not installed." >&2
    echo "fix:  cargo install cargo-ndk --root \"\$HOME/.local\"" >&2
    echo "  (or: cargo install cargo-ndk, then add ~/.cargo/bin to PATH)" >&2
    exit 1
fi

if [ -z "${ANDROID_NDK_ROOT:-}" ]; then
    if [ -n "${ANDROID_HOME:-}" ] && compgen -G "$ANDROID_HOME/ndk/*/" >/dev/null; then
        ANDROID_NDK_ROOT=$(ls -d "$ANDROID_HOME"/ndk/*/ | sort -V | tail -1)
        echo "==> auto-detected ANDROID_NDK_ROOT=$ANDROID_NDK_ROOT"
    else
        echo "error: ANDROID_NDK_ROOT is not set and no NDK found under \$ANDROID_HOME/ndk/." >&2
        echo "fix:  export ANDROID_HOME=\$HOME/.local/share/android-sdk" >&2
        echo "      sdkmanager \"ndk;28.2.13676358\"" >&2
        exit 1
    fi
fi
export ANDROID_NDK_ROOT
export ANDROID_NDK_HOME="$ANDROID_NDK_ROOT"   # cargo-ndk also looks at this name

# The Slint Android backend build script (android-build crate) needs android.jar,
# d8.jar and javac. Check up front with exact fix commands.
if [ -z "${ANDROID_HOME:-}" ] || [ ! -d "$ANDROID_HOME" ]; then
    echo "error: ANDROID_HOME is not set or does not exist." >&2
    echo "fix:  add ANDROID_HOME=/home/\$USER/.local/share/android-sdk to ~/.config/environment.d/android.conf" >&2
    exit 1
fi
# Export explicitly: a shell-local (non-exported) ANDROID_HOME would not reach cargo's build scripts.
export ANDROID_HOME
export ANDROID_SDK_ROOT="$ANDROID_HOME"
export ANDROID_PLATFORM=android-35
if ! compgen -G "$ANDROID_HOME/platforms/android-*/android.jar" >/dev/null; then
    echo "error: no Android platform found under $ANDROID_HOME/platforms/ (android.jar missing)." >&2
    echo "fix:  sdkmanager \"platforms;android-35\" \"build-tools;35.0.0\" \"platform-tools\" \"emulator\" \"ndk;28.2.13676358\" \"system-images;android-35;google_apis;x86_64\"" >&2
    echo "      (note: sdkmanager is all-or-nothing — one bad package spec installs nothing)" >&2
    exit 1
fi
# Pin android.jar explicitly so the build script finds it even if ANDROID_HOME is odd.
export ANDROID_JAR="$(find "$ANDROID_HOME/platforms" -name android.jar | sort -V | tail -1)"
if ! compgen -G "$ANDROID_HOME/build-tools/*/lib/d8.jar" >/dev/null; then
    echo "error: no d8.jar under $ANDROID_HOME/build-tools/ (needed to dex the Slint Java helper)." >&2
    echo "fix:  sdkmanager \"build-tools;35.0.0\"" >&2
    exit 1
fi
if [ -z "${JAVA_HOME:-}" ] && ! command -v javac >/dev/null 2>&1; then
    echo "error: no JDK found (JAVA_HOME unset and javac not on PATH)." >&2
    echo "fix:  sudo pacman -S jdk-openjdk" >&2
    exit 1
fi

ABIS=(arm64-v8a x86_64)
# rustup triples matching the ABIs above (cargo-ndk accepts the ABI names, rustup needs triples)
RUST_TRIPLES=(aarch64-linux-android x86_64-linux-android)

echo "==> ensuring rustup targets: ${RUST_TRIPLES[*]}"
for t in "${RUST_TRIPLES[@]}"; do
    rustup target add "$t" >/dev/null 2>&1 || rustup target install "$t"
done

echo "==> building Rust cdylib for ${ABIS[*]} (API 33, $BUILD_TYPE profile)"
# cargo-ndk passes linker flags via _CARGO_NDK_LDFLAGS, which cargo does NOT put in
# its fingerprint — without this, changing ndk flags (e.g. --link-libcxx-shared)
# would not relink the cached cdylib. Cleaning just our crate keeps deps cached.
for t in "${RUST_TRIPLES[@]}"; do
    cargo clean -p borrowchecker-slint --target "$t" 2>/dev/null || true
done
# Scalar (not array) so an empty value expands to no argument under set -u.
PROFILE_FLAG=""
if [ "$BUILD_TYPE" = release ]; then
    PROFILE_FLAG="--release"
fi
cargo ndk \
    $(for abi in "${ABIS[@]}"; do printf -- '-t %s ' "$abi"; done) \
    --platform 33 \
    --link-libcxx-shared \
    -o android/app/src/main/jniLibs \
    --manifest-path slint/Cargo.toml \
    build $PROFILE_FLAG --lib

# Gradle 8.13 cannot run on JDK > 24 ("Unsupported class file major version").
# If the default java is newer, prefer a JDK 17 for the Gradle invocation.
if command -v java >/dev/null 2>&1; then
    java_major=$(java -version 2>&1 | head -1 | grep -o "[0-9][0-9]*" | head -1)
    if [ "${java_major:-0}" -gt 24 ] && [ -d /usr/lib/jvm/java-17-openjdk ]; then
        export JAVA_HOME=/usr/lib/jvm/java-17-openjdk
        echo "==> default JDK $java_major is too new for Gradle 8.13; using JAVA_HOME=$JAVA_HOME"
    elif [ "${java_major:-0}" -gt 24 ]; then
        echo "warning: default JDK $java_major may be too new for Gradle 8.13; install jdk17-openjdk for a pinned JAVA_HOME" >&2
    fi
fi

echo "==> packaging APK with Gradle ($BUILD_TYPE)"
cd android
case "$BUILD_TYPE" in
    debug)   ./gradlew assembleDebug ;;
    release) ./gradlew assembleRelease ;;
esac

# Gradle names the release output app-release.apk when a signingConfig is
# present (env-provided, see android/app/build.gradle) and
# app-release-unsigned.apk otherwise. Resolve whichever exists and print the
# absolute path as APK=... for callers (CI) to capture.
APK_DIR="app/build/outputs/apk/$BUILD_TYPE"
if [ -f "$APK_DIR/app-$BUILD_TYPE.apk" ]; then
    APK="$APK_DIR/app-$BUILD_TYPE.apk"
elif [ "$BUILD_TYPE" = release ] && [ -f "$APK_DIR/app-release-unsigned.apk" ]; then
    APK="$APK_DIR/app-release-unsigned.apk"
    echo "==> WARNING: unsigned release APK (no signingConfig env). Set ANDROID_KEYSTORE_PATH + ANDROID_STORE_PASSWORD/ANDROID_KEY_ALIAS/ANDROID_KEY_PASSWORD to sign — see docs/RELEASING.md." >&2
else
    echo "error: no APK found under $APK_DIR after the Gradle build." >&2
    exit 1
fi
APK="$PWD/$APK"
echo "APK=$APK"
