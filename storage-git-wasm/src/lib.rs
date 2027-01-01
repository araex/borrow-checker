//! WASM (browser) git storage adapter for BorrowChecker.
//!
//! Implements the [`Storage`] trait over the `git2` crate (0.20) linked
//! against wasm-git's Emscripten build of libgit2 1.9.4, targeting
//! `wasm32-unknown-emscripten`. See README.md for the toolchain setup and
//! the browser constraints (CORS remotes, OPFS/IDBFS persistence, no SSH).
//!
//! **Scaffold status:** the adapter below is a stub — every trait method is
//! `unimplemented!()`. It establishes the crate shape, the public API surface
//! (mirroring `borrowchecker-storage-git`) and the build wiring. The real
//! implementation ports the storage-git adapter logic (bare-repo layout,
//! journal, union-merge sync) to this target.
//!
//! Native targets compile this crate as an empty shell on purpose: the
//! adapter only exists for `wasm32-unknown-emscripten`, and the crate is not
//! a repo workspace member yet, so native CI never builds it.

#[cfg(target_os = "emscripten")]
mod wasm;

#[cfg(target_os = "emscripten")]
pub use wasm::{GitWasmConfig, GitWasmStorage, open};
