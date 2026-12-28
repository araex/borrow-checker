//! Android camera capture for QR invitation import, via the NDK camera2 C
//! API (ACameraManager → ACameraDevice → ACameraCaptureSession → AImageReader).
//!
//! The pattern follows the Android NDK camera documentation and pure-Rust
//! Slint camera projects (notably Zanonymus/zanon-camera, GPL-3.0 like this
//! repo): raw bindings from ndk-sys 0.6 — already in the tree through Slint's
//! Android backend — with a minimal safe wrapper here. ndk-sys declares the
//! camera2ndk externs but not their `#[link]`, so both library links are
//! declared below.
//!
//! The camera streams YUV_420_888 frames; the Y plane already is a grayscale
//! image, which is exactly what QR decoding needs — no color conversion
//! anywhere in the pipeline.
//!
//! Runtime camera permission goes through plain JNI on the NativeActivity
//! (checkSelfPermission / requestPermissions). NativeActivity does not route
//! onRequestPermissionsResult to native code, so the granted state is polled
//! after requesting; a denial is detected early via
//! shouldShowRequestPermissionRationale.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use jni::objects::{JObject, JValue};
use jni::{JNIEnv, JavaVM};
use ndk_sys::{
    ACameraCaptureSession, ACameraCaptureSession_close, ACameraCaptureSession_setRepeatingRequest,
    ACameraCaptureSession_stateCallbacks, ACameraCaptureSession_stopRepeating, ACameraDevice,
    ACameraDevice_StateCallbacks, ACameraDevice_close, ACameraDevice_createCaptureRequest,
    ACameraDevice_createCaptureSession, ACameraDevice_request_template, ACameraIdList,
    ACameraManager, ACameraManager_create, ACameraManager_delete,
    ACameraManager_deleteCameraIdList, ACameraManager_getCameraCharacteristics,
    ACameraManager_getCameraIdList, ACameraManager_openCamera, ACameraMetadata,
    ACameraMetadata_const_entry, ACameraMetadata_free, ACameraMetadata_getConstEntry,
    ACameraOutputTarget, ACameraOutputTarget_create, ACameraOutputTarget_free, ACaptureRequest,
    ACaptureRequest_addTarget, ACaptureRequest_free, ACaptureSessionOutput,
    ACaptureSessionOutput_create, ACaptureSessionOutput_free, ACaptureSessionOutputContainer,
    ACaptureSessionOutputContainer_add, ACaptureSessionOutputContainer_create,
    ACaptureSessionOutputContainer_free, AIMAGE_FORMATS, AImage, AImage_delete, AImage_getHeight,
    AImage_getPlaneData, AImage_getPlanePixelStride, AImage_getPlaneRowStride, AImage_getWidth,
    AImageReader, AImageReader_acquireLatestImage, AImageReader_delete, AImageReader_getWindow,
    AImageReader_new, ANativeWindow, acamera_metadata_enum_acamera_lens_facing,
    acamera_metadata_tag, camera_status_t, media_status_t,
};

use super::{FrameSource, GrayFrame, ScanEvent};

#[link(name = "camera2ndk")]
unsafe extern "C" {}
#[link(name = "mediandk")]
unsafe extern "C" {}

/// PackageManager.PERMISSION_GRANTED.
const PERMISSION_GRANTED: i32 = 0;
const CAMERA_PERMISSION: &str = "android.permission.CAMERA";
/// Give up waiting for the permission dialog after this long.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);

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
fn with_jni<R>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
    let vm_ptr = JVM.load(Ordering::SeqCst);
    let activity_ptr = ACTIVITY.load(Ordering::SeqCst);
    if vm_ptr.is_null() || activity_ptr.is_null() {
        return None;
    }
    // SAFETY: the pointers were captured from the running app's AndroidApp in
    // init_app; the VM outlives the process and the activity is the running
    // NativeActivity. from_raw borrows both without taking ownership.
    let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(activity_ptr.cast()) };
    let result = f(&mut env, &activity);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        return None;
    }
    result.ok()
}

fn has_camera_permission() -> bool {
    with_jni(|env, activity| {
        let permission = env.new_string(CAMERA_PERMISSION)?;
        env.call_method(
            activity,
            "checkSelfPermission",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&permission)],
        )?
        .i()
    })
    .map(|result| result == PERMISSION_GRANTED)
    .unwrap_or(false)
}

fn should_show_rationale() -> bool {
    with_jni(|env, activity| {
        let permission = env.new_string(CAMERA_PERMISSION)?;
        env.call_method(
            activity,
            "shouldShowRequestPermissionRationale",
            "(Ljava/lang/String;)Z",
            &[JValue::Object(&permission)],
        )?
        .z()
    })
    .unwrap_or(false)
}

fn request_camera_permission() {
    with_jni(|env, activity| {
        let permission = env.new_string(CAMERA_PERMISSION)?;
        let permissions = env.new_object_array(1, "java/lang/String", permission)?;
        env.call_method(
            activity,
            "requestPermissions",
            "([Ljava/lang/String;I)V",
            &[JValue::Object(&permissions), JValue::Int(0)],
        )?;
        Ok(())
    });
}

/// Open the back camera, after ensuring the runtime camera permission.
///
/// Returns `Ok(None)` when the scan was cancelled while the permission
/// dialog was up (no error to surface); `Err` on denial, timeout, or camera
/// failure.
pub fn open_with_permission(
    sink: &dyn Fn(ScanEvent),
    stop: &AtomicBool,
) -> Result<Option<AndroidCamera>, String> {
    if !has_camera_permission() {
        sink(ScanEvent::Status(
            "Allow camera access to scan the invite code…".to_string(),
        ));
        request_camera_permission();
        // NativeActivity does not forward onRequestPermissionsResult to
        // native code, so poll the granted state. A denial shows up as the
        // rationale flag; "don't ask again" is indistinguishable from a
        // dialog still being up and ends at the timeout.
        let start = Instant::now();
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if has_camera_permission() {
                break;
            }
            if should_show_rationale() {
                return Err(
                    "Camera permission was denied — allow camera access in Settings to scan an invite code."
                        .to_string(),
                );
            }
            if start.elapsed() >= PERMISSION_TIMEOUT {
                return Err(
                    "Camera permission was not granted — allow camera access to scan an invite code."
                        .to_string(),
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    AndroidCamera::open().map(|camera| {
        sink(ScanEvent::Status(
            "Point the camera at the invite QR code".to_string(),
        ));
        Some(camera)
    })
}

fn ok(status: camera_status_t, what: &str) -> Result<(), String> {
    if status.0 == 0 {
        Ok(())
    } else {
        Err(format!("{what} failed (camera status {})", status.0))
    }
}

fn media_ok(status: media_status_t, what: &str) -> Result<(), String> {
    if status.0 == media_status_t::AMEDIA_OK.0 {
        Ok(())
    } else {
        Err(format!("{what} failed (media status {})", status.0))
    }
}

/// Read a single metadata entry; `None` when the camera does not expose it.
///
/// # Safety
/// `meta` must be a live ACameraMetadata from getCameraCharacteristics.
unsafe fn entry(
    meta: *const ACameraMetadata,
    tag: acamera_metadata_tag,
) -> Option<ACameraMetadata_const_entry> {
    // SAFETY: `meta` is a live ACameraMetadata per the caller's contract; a
    // zeroed entry is a valid out-parameter for getConstEntry.
    unsafe {
        let mut entry: ACameraMetadata_const_entry = std::mem::zeroed();
        if ACameraMetadata_getConstEntry(meta, tag.0, &mut entry).0 == 0 {
            Some(entry)
        } else {
            None
        }
    }
}

/// Pick a preview stream size from SCALER_AVAILABLE_STREAM_CONFIGURATIONS
/// (format, width, height, input/output quads): the largest YUV_420_888
/// output that still fits 1280x720 keeps decoding cheap, falling back to the
/// smallest YUV output on low-end cameras.
fn pick_preview_size(configs: &[i32]) -> Option<(i32, i32)> {
    let yuv_format = AIMAGE_FORMATS::AIMAGE_FORMAT_YUV_420_888.0 as i32;
    let yuv: Vec<(i32, i32)> = configs
        .chunks_exact(4)
        .filter(|c| c[0] == yuv_format && c[3] == 0)
        .map(|c| (c[1], c[2]))
        .collect();
    yuv.iter()
        .filter(|(w, h)| *w <= 1280 && *h <= 720)
        .max_by_key(|(w, h)| w * h)
        .or_else(|| yuv.iter().min_by_key(|(w, h)| w * h))
        .copied()
}

// Device and session state callbacks. Errors surface through frame
// acquisition (acquireLatestImage starts failing), so these only need to
// exist; the context is null.
unsafe extern "C" fn on_device_disconnected(_context: *mut c_void, _device: *mut ACameraDevice) {}
unsafe extern "C" fn on_device_error(
    _context: *mut c_void,
    _device: *mut ACameraDevice,
    _error: i32,
) {
}
unsafe extern "C" fn on_session_state(_context: *mut c_void, _session: *mut ACameraCaptureSession) {
}

/// An open back camera streaming YUV_420_888 frames into an AImageReader.
///
/// All NDK calls happen on the scan worker thread that owns this value; it
/// never crosses threads while in use.
pub struct AndroidCamera {
    manager: *mut ACameraManager,
    device: *mut ACameraDevice,
    session: *mut ACameraCaptureSession,
    container: *mut ACaptureSessionOutputContainer,
    output: *mut ACaptureSessionOutput,
    request: *mut ACaptureRequest,
    target: *mut ACameraOutputTarget,
    reader: *mut AImageReader,
    rotation: u32,
}

// SAFETY: see the struct doc — single-threaded ownership by the scan worker.
unsafe impl Send for AndroidCamera {}

impl AndroidCamera {
    fn open() -> Result<Self, String> {
        // Fields start null so a failure at any step cleans up through Drop.
        let mut camera = AndroidCamera {
            manager: ptr::null_mut(),
            device: ptr::null_mut(),
            session: ptr::null_mut(),
            container: ptr::null_mut(),
            output: ptr::null_mut(),
            request: ptr::null_mut(),
            target: ptr::null_mut(),
            reader: ptr::null_mut(),
            rotation: 0,
        };
        // SAFETY: all calls below are NDK camera2 API on valid handles
        // created in this function; raw pointers are checked for null where
        // the API can fail.
        unsafe {
            camera.manager = ACameraManager_create();
            if camera.manager.is_null() {
                return Err("could not create the camera manager".to_string());
            }

            // Pick the back camera with a usable YUV preview stream. The id
            // is copied out before the id list is freed.
            let mut list: *mut ACameraIdList = ptr::null_mut();
            ok(
                ACameraManager_getCameraIdList(camera.manager, &mut list),
                "listing cameras",
            )?;
            let mut chosen: Option<(std::ffi::CString, u32, (i32, i32))> = None;
            for i in 0..(*list).numCameras as isize {
                let id = *(*list).cameraIds.offset(i);
                let mut meta: *mut ACameraMetadata = ptr::null_mut();
                if ACameraManager_getCameraCharacteristics(camera.manager, id, &mut meta).0 != 0 {
                    continue;
                }
                let facing = entry(meta, acamera_metadata_tag::ACAMERA_LENS_FACING)
                    .map(|e| *e.data.u8_ as i32);
                let orientation = entry(meta, acamera_metadata_tag::ACAMERA_SENSOR_ORIENTATION)
                    .map(|e| *e.data.i32_)
                    .unwrap_or(0);
                let size = entry(
                    meta,
                    acamera_metadata_tag::ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS,
                )
                .and_then(|e| {
                    pick_preview_size(std::slice::from_raw_parts(e.data.i32_, e.count as usize))
                });
                ACameraMetadata_free(meta);
                if facing
                    == Some(
                        acamera_metadata_enum_acamera_lens_facing::ACAMERA_LENS_FACING_BACK.0
                            as i32,
                    )
                    && let Some(size) = size
                {
                    chosen = Some((
                        CStr::from_ptr(id).to_owned(),
                        orientation.rem_euclid(360) as u32,
                        size,
                    ));
                    break;
                }
            }
            ACameraManager_deleteCameraIdList(list);
            let (id, orientation, (width, height)) =
                chosen.ok_or("no back camera with a usable preview stream")?;
            camera.rotation = orientation;

            let mut device_callbacks = ACameraDevice_StateCallbacks {
                context: ptr::null_mut(),
                onDisconnected: Some(on_device_disconnected),
                onError: Some(on_device_error),
            };
            ok(
                ACameraManager_openCamera(
                    camera.manager,
                    id.as_ptr() as *const c_char,
                    &mut device_callbacks,
                    &mut camera.device,
                ),
                "opening the camera",
            )?;

            media_ok(
                AImageReader_new(
                    width,
                    height,
                    AIMAGE_FORMATS::AIMAGE_FORMAT_YUV_420_888.0 as i32,
                    2,
                    &mut camera.reader,
                ),
                "creating the image reader",
            )?;
            let mut window: *mut ANativeWindow = ptr::null_mut();
            media_ok(
                AImageReader_getWindow(camera.reader, &mut window),
                "getting the image reader window",
            )?;

            ok(
                ACaptureSessionOutputContainer_create(&mut camera.container),
                "creating the session output container",
            )?;
            ok(
                ACaptureSessionOutput_create(window, &mut camera.output),
                "creating the session output",
            )?;
            ok(
                ACaptureSessionOutputContainer_add(camera.container, camera.output),
                "adding the session output",
            )?;
            ok(
                ACameraDevice_createCaptureRequest(
                    camera.device,
                    ACameraDevice_request_template::TEMPLATE_PREVIEW,
                    &mut camera.request,
                ),
                "creating the preview request",
            )?;
            ok(
                ACameraOutputTarget_create(window, &mut camera.target),
                "creating the output target",
            )?;
            ok(
                ACaptureRequest_addTarget(camera.request, camera.target),
                "adding the request target",
            )?;

            let session_callbacks = ACameraCaptureSession_stateCallbacks {
                context: ptr::null_mut(),
                onClosed: Some(on_session_state),
                onReady: Some(on_session_state),
                onActive: Some(on_session_state),
            };
            ok(
                ACameraDevice_createCaptureSession(
                    camera.device,
                    camera.container,
                    &session_callbacks,
                    &mut camera.session,
                ),
                "creating the capture session",
            )?;
            let mut request = camera.request;
            ok(
                ACameraCaptureSession_setRepeatingRequest(
                    camera.session,
                    ptr::null_mut(),
                    1,
                    &mut request,
                    ptr::null_mut(),
                ),
                "starting the preview stream",
            )?;
        }
        Ok(camera)
    }
}

impl FrameSource for AndroidCamera {
    fn next_frame(&mut self) -> Result<Option<GrayFrame>, String> {
        // SAFETY: self.reader is a live AImageReader owned by this camera;
        // the acquired image is deleted before returning.
        unsafe {
            let mut image: *mut AImage = ptr::null_mut();
            let status = AImageReader_acquireLatestImage(self.reader, &mut image);
            if status.0 == media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE.0 {
                return Ok(None);
            }
            media_ok(status, "acquiring a camera frame")?;
            let frame = copy_y_plane(image);
            AImage_delete(image);
            frame.map(Some)
        }
    }

    fn upright_rotation(&self) -> u32 {
        self.rotation
    }
}

/// Copy the Y plane (plane 0) of a YUV_420_888 image into a grayscale frame,
/// honoring row and pixel strides and clamping reads to the plane length.
///
/// # Safety
/// `image` must be a live acquired AImage in YUV_420_888 format.
unsafe fn copy_y_plane(image: *mut AImage) -> Result<GrayFrame, String> {
    // SAFETY: `image` is a live acquired YUV_420_888 AImage per the caller's
    // contract; plane 0 is its Y plane and reads are clamped to the plane
    // length reported by the API.
    unsafe {
        let mut width = 0;
        let mut height = 0;
        media_ok(
            AImage_getWidth(image, &mut width),
            "reading the frame width",
        )?;
        media_ok(
            AImage_getHeight(image, &mut height),
            "reading the frame height",
        )?;
        let mut data: *mut u8 = ptr::null_mut();
        let mut data_len: i32 = 0;
        media_ok(
            AImage_getPlaneData(image, 0, &mut data, &mut data_len),
            "reading the Y plane",
        )?;
        let mut row_stride = 0;
        let mut pixel_stride = 0;
        media_ok(
            AImage_getPlaneRowStride(image, 0, &mut row_stride),
            "reading the Y row stride",
        )?;
        media_ok(
            AImage_getPlanePixelStride(image, 0, &mut pixel_stride),
            "reading the Y pixel stride",
        )?;
        if width <= 0 || height <= 0 || data.is_null() || row_stride <= 0 || pixel_stride <= 0 {
            return Err("camera frame has an invalid Y plane".to_string());
        }
        let (w, h) = (width as usize, height as usize);
        let (row_stride, pixel_stride, data_len) = (
            row_stride as usize,
            pixel_stride as usize,
            data_len as usize,
        );
        let mut pixels = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let offset = y * row_stride + x * pixel_stride;
                if offset >= data_len {
                    return Err("camera frame Y plane is shorter than its dimensions".to_string());
                }
                pixels[y * w + x] = *data.add(offset);
            }
        }
        GrayFrame::new(w, h, pixels)
    }
}

impl Drop for AndroidCamera {
    fn drop(&mut self) {
        // SAFETY: teardown in reverse order of creation; every pointer is
        // checked for null so partially-opened cameras clean up safely.
        unsafe {
            if !self.session.is_null() {
                ACameraCaptureSession_stopRepeating(self.session);
                ACameraCaptureSession_close(self.session);
            }
            if !self.target.is_null() {
                ACameraOutputTarget_free(self.target);
            }
            if !self.request.is_null() {
                ACaptureRequest_free(self.request);
            }
            if !self.output.is_null() {
                ACaptureSessionOutput_free(self.output);
            }
            if !self.container.is_null() {
                ACaptureSessionOutputContainer_free(self.container);
            }
            if !self.reader.is_null() {
                AImageReader_delete(self.reader);
            }
            if !self.device.is_null() {
                ACameraDevice_close(self.device);
            }
            if !self.manager.is_null() {
                ACameraManager_delete(self.manager);
            }
        }
    }
}
