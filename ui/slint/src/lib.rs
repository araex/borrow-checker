#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    let root = app.internal_data_path().expect("private app storage");
    slint::android::init(app).unwrap();
    run(bc_host::Client::open(root)).unwrap();
}
mod app;
pub use app::run;
