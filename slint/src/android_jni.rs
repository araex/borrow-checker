//! Shared JNI bridge on the NativeActivity: the captured JavaVM/activity
//! pointers and the attach-and-call helpers. Used by the QR camera permission
//! calls (scan/camera_android.rs) and the Android Keystore secret store
//! (secret_store.rs).
//!
//! The pointers are captured from `android_main` before the Slint backend
//! init consumes the app handle; the VM outlives the process and the activity
//! is the running NativeActivity, so both stay valid for the process lifetime.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use jni::objects::JObject;
use jni::{JNIEnv, JavaVM};

static JVM: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ACTIVITY: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

/// Capture the VM and activity pointers for JNI calls. Called from
/// `android_main` before the Slint backend init consumes the app handle.
pub fn init_app(vm: *mut c_void, activity: *mut c_void) {
    JVM.store(vm, Ordering::SeqCst);
    ACTIVITY.store(activity, Ordering::SeqCst);
}

/// Run `f` with a JNI environment attached to the current thread and the
/// NativeActivity object. Returns `None` on any JNI failure or pending
/// exception (cleared so it cannot poison later calls).
pub fn with_jni<R>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
    with_jni_err(|env, activity| f(env, activity).map_err(|e| e.to_string())).ok()
}

/// Like [`with_jni`], but preserves the failure as an error string instead of
/// collapsing it to `None` — for callers that must distinguish "bridge
/// unavailable" from a specific failure (e.g. secret-store detection).
pub fn with_jni_err<R>(
    f: impl FnOnce(&mut JNIEnv, &JObject) -> Result<R, String>,
) -> Result<R, String> {
    let vm_ptr = JVM.load(Ordering::SeqCst);
    let activity_ptr = ACTIVITY.load(Ordering::SeqCst);
    if vm_ptr.is_null() || activity_ptr.is_null() {
        return Err("JNI bridge not initialized (no captured VM/activity)".to_string());
    }
    // SAFETY: the pointers were captured from the running app's AndroidApp in
    // init_app; the VM outlives the process and the activity is the running
    // NativeActivity. from_raw borrows both without taking ownership.
    let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(activity_ptr.cast()) };
    let result = f(&mut env, &activity);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        return Err("JNI call raised a Java exception".to_string());
    }
    result
}
