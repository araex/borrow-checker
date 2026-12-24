fn main() {
    slint_build::compile("ui/app.slint").expect("failed to compile ui/app.slint");

    // Android only: provide std::__ndk1::__hash_memory, which prebuilt Skia
    // references but NDK r28+'s libc++_shared.so no longer exports.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        cc::Build::new()
            .cpp(true)
            .file("android-compat/hash_memory_shim.cpp")
            .compile("android_compat_shim");
    }
}
