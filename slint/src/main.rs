//! Desktop entry point (Linux/macOS/Windows) for the BorrowChecker Slint POC.
//! On Android the app is entered via `android_main` in the library crate instead.

fn main() {
    borrowchecker_slint::run();
}
