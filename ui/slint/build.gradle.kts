plugins { id("com.android.application") }

android {
    namespace = "org.borrowchecker.slint"
    compileSdk = 35
    defaultConfig {
        applicationId = "org.borrowchecker.slint"
        minSdk = 33
        targetSdk = 35
        versionCode = 1
        versionName = "0.1"
    }
    sourceSets["main"].jniLibs.srcDir("../../target/android/slint")
}
