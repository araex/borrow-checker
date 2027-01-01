//! Build guard rails for the wasm git adapter.
//!
//! The actual libgit2 linkage is performed by libgit2-sys (through
//! pkg-config) when building for `wasm32-unknown-emscripten`; this script
//! only surfaces misconfiguration early. See README.md ("Building") for the
//! full toolchain setup: emsdk plus wasm-git's Emscripten libgit2 1.9.4
//! build, exposed through a pkg-config `.pc` file.

use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=LIBGIT2_NO_VENDOR");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_ALLOW_CROSS");

    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("emscripten") {
        return;
    }
    if env::var_os("PKG_CONFIG_PATH").is_none() {
        println!(
            "cargo:warning=borrowchecker-storage-git-wasm: PKG_CONFIG_PATH is not set. \
             libgit2-sys will fall back to its vendored libgit2 build, which cannot \
             compile for wasm32-unknown-emscripten. Point PKG_CONFIG_PATH at a \
             libgit2.pc for wasm-git's Emscripten libgit2 1.9.4 build and set \
             LIBGIT2_NO_VENDOR=1 (see README.md, \"Building\")."
        );
    }
    if env::var_os("LIBGIT2_NO_VENDOR").is_none() {
        println!(
            "cargo:warning=borrowchecker-storage-git-wasm: LIBGIT2_NO_VENDOR is not set; \
             set LIBGIT2_NO_VENDOR=1 so libgit2-sys uses the pkg-config libgit2 \
             instead of attempting a vendored C build (see README.md, \"Building\")."
        );
    }
}
