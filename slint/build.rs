fn main() {
    // Best-effort build id: the git short SHA when building from a checkout
    // (dev, and the Flatpak build's file:// clone). F-Droid builds from a
    // source tarball without .git, so this falls back to "unknown" and the
    // startup log line then carries the version only.
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|sha| sha.trim().to_string())
        .filter(|sha| !sha.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=BORROWCHECKER_GIT_SHA={sha}");

    // ElementHandle lookups in slint/tests/ui_fixture.rs need compiler debug
    // info. Keep release/Android builds free of this test-only metadata.
    if cfg!(debug_assertions) {
        println!("cargo:rustc-env=SLINT_EMIT_DEBUG_INFO=1");
    }
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new().with_debug_info(cfg!(debug_assertions)),
    )
    .expect("failed to compile ui/app.slint");

    // Android only: provide std::__ndk1::__hash_memory, which prebuilt Skia
    // references but NDK r28+'s libc++_shared.so no longer exports.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        cc::Build::new()
            .cpp(true)
            .file("android-compat/hash_memory_shim.cpp")
            .compile("android_compat_shim");
    }
}
