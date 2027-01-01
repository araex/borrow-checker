# storage-git-wasm

WASM (browser) git storage adapter for BorrowChecker. Implements the
[`Storage`](../storage/src/lib.rs) trait over the `git2` crate linked against
**wasm-git's Emscripten build of libgit2 1.9.4**, targeting
`wasm32-unknown-emscripten`.

**Status: scaffold.** The adapter is a stub (`unimplemented!()` bodies) that
establishes the crate shape, public API (mirroring `storage-git`) and build
wiring. Not a repo workspace member yet, so repo CI, `Cargo.lock` and flatpak
vendored sources are untouched; membership comes with the real implementation.

Feasibility was spiked end-to-end (2026-12-31): a Rust binary using `git2`
compiled for `wasm32-unknown-emscripten`, linked with emcc against wasm-git's
libgit2, and ran **in Firefox 162** — `git2::Repository::init_bare()` succeeded
inside the browser against the Emscripten FS.

## Why a separate crate

- The repo's `storage-git` pins `git2` 0.22 → `libgit2-sys` 0.19 → libgit2
  **2.0.x**. wasm-git maintains Emscripten patches only for libgit2 **1.9.4**;
  building 2.0.0 under emcc fails (NTLM configure error, `size_t` vs
  `unsigned int` overflow-builtin errors in `src/util/integer.h`) and would
  require porting and maintaining a wasm patch set ourselves.
- This crate therefore pins `git2` **0.20.0** (`libgit2-sys` 0.18.0+1.9.0,
  which accepts system libgit2 1.9.0..1.10.0) and links wasm-git's prebuilt
  1.9.4. Native `storage-git` stays on git2 0.22 untouched.
- The `git2 = "=0.20.0"` pin and the committed `Cargo.lock` are
  **load-bearing**: `libgit2-sys` 0.18.9+ probes for system libgit2 >= 1.9.7
  and would reject wasm-git's 1.9.4.

## Building

Requirements:

1. **emsdk** (Emscripten SDK), e.g. cloned to `.wasm-spike/emsdk`:
   `git clone https://github.com/emscripten-core/emsdk.git && ./emsdk install latest && ./emsdk activate latest`
2. **wasm-git's libgit2 1.9.4 build** (static lib + headers):
   clone `petersalomonsen/wasm-git`, run `setup.sh` (fetches libgit2 1.9.4 and
   applies its patches), then `emscriptenbuild/build.sh Release` with emsdk
   sourced. Produces `emscriptenbuild/libgit2/liblibgit2package.a`.
   - Carry the one-line fix for wasm-git's latent missing symbol
     `git_http__expect_continue` (defined by every HTTP transport except their
     `emscriptenhttp.c`; any git2 consumer that pulls `settings.c.o` hits an
     undefined symbol at link time): add `bool git_http__expect_continue = false;`
     to `emscriptenhttp.c` (also in `libgit2patchedfiles/`, which `build.sh`
     re-copies from). Worth upstreaming.
3. **pkg-config shim** exposing that build as `libgit2` version 1.9.4, e.g.:
   ```ini
   libdir=/path/to/probe-lib          # contains libgit2.a -> liblibgit2package.a
   includedir=/path/to/wasm-git/libgit2/include
   buildincludedir=/path/to/wasm-git/emscriptenbuild/libgit2/include
   Name: libgit2
   Version: 1.9.4
   Libs: -L${libdir} -lgit2
   Cflags: -I${includedir} -I${buildincludedir}
   ```

Build command:

```sh
source /path/to/emsdk/emsdk_env.sh
RUSTFLAGS="-C link-arg=-sSTACK_SIZE=1048576 -C link-arg=-sALLOW_MEMORY_GROWTH=1" \
PKG_CONFIG_ALLOW_CROSS=1 \
PKG_CONFIG_PATH=/path/to/probe-pkgconfig \
LIBGIT2_NO_VENDOR=1 \
cargo build --target wasm32-unknown-emscripten
```

- `LIBGIT2_NO_VENDOR=1` makes libgit2-sys use the pkg-config libgit2 instead
  of attempting a vendored C build (which cannot work on this target).
- The `RUSTFLAGS` link args are required: the default 64 KiB stack overflows
  in libgit2's filebuf paths, and memory growth must be allowed.
- `PKG_CONFIG_ALLOW_CROSS=1` is needed because pkg-config refuses
  cross-compilation probes by default.

## Browser constraints (design inputs for the implementation)

- **Persistence**: Emscripten's default MEMFS is volatile. The JS host must
  mount IDBFS (+ `syncfs`) or WASMFS/OPFS for durable storage; Rust `std::fs`
  on this target rides the same FS, so adapter file code works unchanged
  inside one wasm module. wasm-git ships OPFS helpers (`lg2_opfs_auto.js`,
  WASMFS build variants) to learn from.
- **Remotes**: HTTPS only, via wasm-git's fetch-based `emscriptenhttp`
  transport compiled into its libgit2 — the git server **must send CORS
  headers**. SSH is impossible in a browser (no TCP sockets).
- **Threading**: keep the build single-threaded to avoid SharedArrayBuffer /
  COOP-COEP header requirements.
- **Slint shell**: `backend-winit` supports wasm; the shell's native deps
  (keyring, ureq, camera, gstreamer) need target gates. `borrowchecker-core`
  and `borrowchecker-storage` compile on wasm with just the `uuid/js` feature.

## License notes

wasm-git is GPLv2 with the libgit2 linking exception — the same terms as the
libgit2 this repo already links natively via `git2` (vendored). No new
license constraint (R6/R11 unaffected).
