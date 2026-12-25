#!/bin/sh
# Compile-only fallback when the NDK is present but the SDK platform is missing.
# Robolectric supplies Android 15 classes. This does not link resources or build APKs.
set -eu
cd "$(dirname "$0")/.."
work="$PWD/target/android-check"
mkdir -p "$work/libs"
fetch() {
    if [ ! -s "$2" ]; then
        curl --fail --silent --show-error --location --retry 2 "$1" -o "$2.part"
        mv "$2.part" "$2"
    fi
}
google=https://dl.google.com/dl/android/maven2
v=15-robolectric-12650502
export ANDROID_JAR="$work/android-all-15.jar" ANDROID_D8_JAR="$work/r8.jar"
fetch "https://repo.maven.apache.org/maven2/org/robolectric/android-all/$v/android-all-$v.jar" "$ANDROID_JAR"
fetch "$google/com/android/tools/r8/8.7.18/r8-8.7.18.jar" "$ANDROID_D8_JAR"
sh android/native.sh

# Extract compile-time classes only. The actual app uses AGP dependency resolution.
aar() {
    name=${1##*/}
    fetch "$google/androidx/$1/$2/$name-$2.aar" "$work/$name.aar"
    unzip -p "$work/$name.aar" classes.jar > "$work/libs/$name.jar"
}
aar activity/activity 1.10.1
aar activity/activity-compose 1.10.1
aar core/core 1.15.0
aar savedstate/savedstate 1.2.1
for module in runtime-android viewmodel-android viewmodel-savedstate; do
    aar "lifecycle/lifecycle-$module" 2.8.7
done
fetch "$google/androidx/lifecycle/lifecycle-common-jvm/2.8.7/lifecycle-common-jvm-2.8.7.jar" "$work/libs/lifecycle.jar"
for module in ui/ui ui/ui-unit ui/ui-graphics ui/ui-geometry ui/ui-text ui/ui-util \
              runtime/runtime runtime/runtime-saveable foundation/foundation foundation/foundation-layout \
              animation/animation animation/animation-core material/material-ripple; do
    aar "compose/$module-android" 1.7.8
done
aar compose/material3/material3-android 1.3.2
echo 'rootProject.name = "compose-check"' > "$work/settings.gradle.kts"
cat > "$work/build.gradle.kts" <<'GRADLE'
plugins {
    kotlin("jvm") version "2.1.20"
    id("org.jetbrains.kotlin.plugin.compose") version "2.1.20"
}
repositories { mavenCentral() }
kotlin.sourceSets["main"].kotlin.srcDirs("../../android/binding/src/main/kotlin", "../../ui/compose/src/main/kotlin")
dependencies {
    implementation(fileTree("libs") { include("*.jar") })
    implementation(files("android-all-15.jar"))
    implementation("com.google.code.gson:gson:2.11.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.1")
}
GRADLE
gradle -p "$work" compileKotlin
