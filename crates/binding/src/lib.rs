use jni::{
    objects::{JObject, JString},
    sys::jstring,
    JNIEnv,
};

#[no_mangle]
pub extern "system" fn Java_trip_Client_exchange(
    mut env: JNIEnv,
    _client: JObject,
    root: JString,
    device: JString,
    json: JString,
) -> jstring {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> jni::errors::Result<_> {
            let root: String = env.get_string(&root)?.into();
            let device: String = env.get_string(&device)?.into();
            let json: String = env.get_string(&json)?.into();
            let response = bc_host::Client::open(root.into()).exchange(&device, &json);
            Ok(env.new_string(response)?.into_raw())
        },
    ));
    match result {
        Ok(Ok(value)) => value,
        _ => {
            let _ = env.throw_new("java/lang/IllegalStateException", "Trip exchange failed");
            std::ptr::null_mut()
        }
    }
}
