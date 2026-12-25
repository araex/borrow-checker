fn main() -> Result<(), slint::PlatformError> {
    bc_slint::run(bc_host::desktop())
}
