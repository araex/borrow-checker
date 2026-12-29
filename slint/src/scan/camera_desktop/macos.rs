//! macOS camera capture for QR invitation import, via AVFoundation through
//! the nokhwa crate (`input-avfoundation` backend).
//!
//! nokhwa's AVFoundation `frame()` blocks on an internal channel until the
//! next frame arrives, with no timeout — a stalled camera would block
//! forever, and [`FrameSource::next_frame`] must not block indefinitely
//! (the scan loop polls its stop flag between calls, so a stuck source
//! would make cancel unresponsive). The capture therefore runs on a
//! dedicated pump thread that owns the nokhwa camera end to end — nokhwa's
//! `Camera` is not `Send` without its `output-threaded` feature, so it
//! cannot cross threads anyway. This [`FrameSource`] only reads from a
//! bounded channel with a timeout, keeping cancel responsive even if the
//! pump is stuck. Dropping the source signals the pump to stop the stream
//! (camera LED off) without joining it: joining could freeze the UI behind
//! a stalled pump, and a stalled pump thread is reclaimed at process exit.
//!
//! Camera permission goes through nokhwa's own `nokhwa_check` /
//! `nokhwa_initialize` wrappers around AVFoundation's authorization API.
//!
//! Frame conversion distrusts nokhwa's format label: its AVFoundation
//! bindings map biplanar 4:2:0 (`420v`/`420f`) buffers to
//! `FrameFormat::YUYV`, so [`convert::auto_to_gray`] identifies the real
//! layout from the buffer length before trusting the label.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, SyncSender, TrySendError, channel, sync_channel,
};
use std::time::{Duration, Instant};

use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType,
    Resolution,
};
use nokhwa::{Buffer, Camera};

use super::super::{FrameSource, GrayFrame, ScanEvent};
use super::convert;

/// Give up waiting for the permission dialog after this long (mirrors the
/// Android flow's timeout).
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
/// How long [`MacCamera::next_frame`] waits for a pump frame before
/// reporting "no frame yet".
const FRAME_POLL_TIMEOUT: Duration = Duration::from_millis(100);
/// How long opening the camera may take before it is declared failed.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
/// Frame layouts this backend can convert to grayscale, in preference
/// order: packed/planar YUV first (trivial luma extraction), MJPEG last
/// (JPEG decode per frame).
const WANTED_FORMATS: &[FrameFormat] = &[
    FrameFormat::YUYV,
    FrameFormat::NV12,
    FrameFormat::GRAY,
    FrameFormat::RAWRGB,
    FrameFormat::RAWBGR,
    FrameFormat::MJPEG,
];

/// Open the first AVFoundation camera, after ensuring camera permission.
///
/// Returns `Ok(None)` when the scan was cancelled while the permission
/// dialog was up (no error to surface); `Err` on denial, timeout, or camera
/// failure — mirroring `camera_android::open_with_permission`.
pub fn open_with_permission(
    sink: &dyn Fn(ScanEvent),
    stop: &AtomicBool,
) -> Result<Option<MacCamera>, String> {
    if !ensure_permission(sink, stop)? {
        return Ok(None);
    }
    let cameras = nokhwa::query(ApiBackend::AVFoundation)
        .map_err(|error| format!("Listing cameras failed: {error}"))?;
    let Some(info) = cameras.first() else {
        return Err("No camera was found — connect a camera to scan an invite code.".to_string());
    };
    let camera = MacCamera::start(info.index().clone())?;
    sink(ScanEvent::Status(
        "Point the camera at the invite QR code".to_string(),
    ));
    Ok(Some(camera))
}

/// Ensure camera permission, requesting it when the system has not decided
/// yet. Returns `Ok(false)` when the scan was cancelled while the dialog
/// was up.
///
/// `nokhwa_check` is false both when permission is undetermined and when it
/// was denied; `nokhwa_initialize` answers through its callback either way
/// (immediately with `false` when access was already denied, after the
/// dialog otherwise), so one wait covers both cases.
fn ensure_permission(sink: &dyn Fn(ScanEvent), stop: &AtomicBool) -> Result<bool, String> {
    if nokhwa::nokhwa_check() {
        return Ok(true);
    }
    sink(ScanEvent::Status(
        "Allow camera access to scan the invite code…".to_string(),
    ));
    let (granted_tx, granted_rx) = channel();
    nokhwa::nokhwa_initialize(move |granted| {
        let _ = granted_tx.send(granted);
    });
    let start = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        match granted_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(true) => return Ok(true),
            Ok(false) => {
                return Err("Camera permission was denied — allow camera access in System Settings → Privacy & Security → Camera to scan an invite code.".to_string());
            }
            Err(RecvTimeoutError::Timeout) => {
                if start.elapsed() >= PERMISSION_TIMEOUT {
                    return Err(
                        "Camera permission was not granted — allow camera access to scan an invite code."
                            .to_string(),
                    );
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("The camera permission request did not answer.".to_string());
            }
        }
    }
}

/// A running macOS capture session: frames arrive from the pump thread
/// through a bounded channel.
pub struct MacCamera {
    frames: Receiver<Result<GrayFrame, String>>,
    pump_stop: Arc<AtomicBool>,
}

impl MacCamera {
    /// Spawn the pump thread and wait for the camera to start streaming.
    fn start(index: CameraIndex) -> Result<Self, String> {
        let (startup_tx, startup_rx) = channel::<Result<(), String>>();
        // Bounded: a slow scan loop must not let the pump queue frames
        // without bound; surplus preview frames are dropped instead.
        let (frame_tx, frame_rx) = sync_channel::<Result<GrayFrame, String>>(2);
        let pump_stop = Arc::new(AtomicBool::new(false));
        let thread_stop = pump_stop.clone();
        std::thread::spawn(move || pump(index, frame_tx, startup_tx, thread_stop));
        match startup_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                frames: frame_rx,
                pump_stop,
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => Err("Starting the camera timed out.".to_string()),
        }
    }
}

impl FrameSource for MacCamera {
    fn next_frame(&mut self) -> Result<Option<GrayFrame>, String> {
        match self.frames.recv_timeout(FRAME_POLL_TIMEOUT) {
            Ok(Ok(frame)) => Ok(Some(frame)),
            Ok(Err(error)) => Err(error),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err("The camera stream ended unexpectedly.".to_string())
            }
        }
    }
}

impl Drop for MacCamera {
    fn drop(&mut self) {
        // Signal the pump to stop the stream (camera LED off). The pump
        // checks the flag between frames, so a healthy camera stops within
        // one frame interval. We deliberately do not join the pump thread:
        // nokhwa's blocking frame() could keep a stalled pump asleep
        // indefinitely, and joining here would freeze the UI's cancel path.
        self.pump_stop.store(true, Ordering::Relaxed);
    }
}

/// Pump thread body: own the nokhwa camera end to end, convert each frame
/// to grayscale, and forward it. Reports startup success or failure through
/// `startup_tx`, then streams until `stop` is set, the receiver goes away,
/// or capture fails — in every case stopping the stream on the way out.
fn pump(
    index: CameraIndex,
    frame_tx: SyncSender<Result<GrayFrame, String>>,
    startup_tx: std::sync::mpsc::Sender<Result<(), String>>,
    stop: Arc<AtomicBool>,
) {
    let mut camera = match open_camera(index) {
        Ok(camera) => camera,
        Err(error) => {
            let _ = startup_tx.send(Err(error));
            return;
        }
    };
    if startup_tx.send(Ok(())).is_err() {
        // The opener stopped waiting; do not leave the stream running.
        let _ = camera.stop_stream();
        return;
    }
    while !stop.load(Ordering::Relaxed) {
        let result = camera
            .frame()
            .map_err(|error| format!("Reading a camera frame failed: {error}"))
            .and_then(|buffer| to_gray(&buffer));
        let failed = result.is_err();
        match frame_tx.try_send(result) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => break,
        }
        if failed {
            break;
        }
    }
    let _ = camera.stop_stream();
}

/// Open the camera and start its stream, trying progressively looser format
/// requests: an exact modest YUYV stream first (cheap luma extraction, cheap
/// decoding), then the closest listed YUV format, then any convertible
/// format at the camera's highest resolution.
fn open_camera(index: CameraIndex) -> Result<Camera, String> {
    let preferred = CameraFormat::new_from(640, 480, FrameFormat::YUYV, 30);
    let attempts = [
        RequestedFormat::with_formats(RequestedFormatType::Exact(preferred), WANTED_FORMATS),
        RequestedFormat::with_formats(
            RequestedFormatType::Closest(preferred),
            &WANTED_FORMATS[..3],
        ),
        RequestedFormat::with_formats(
            RequestedFormatType::AbsoluteHighestResolution,
            WANTED_FORMATS,
        ),
    ];
    let mut last_error = String::new();
    for requested in attempts {
        match Camera::with_backend(index.clone(), requested, ApiBackend::AVFoundation) {
            Ok(mut camera) => match camera.open_stream() {
                Ok(()) => return Ok(camera),
                Err(error) => last_error = format!("Starting the camera stream failed: {error}"),
            },
            Err(error) => last_error = format!("Opening the camera failed: {error}"),
        }
    }
    Err(if last_error.is_empty() {
        "Opening the camera failed.".to_string()
    } else {
        last_error
    })
}

/// Convert one nokhwa buffer to a grayscale frame, mapping nokhwa's format
/// label to a [`FrameLayout`] and letting [`auto_to_gray`] disambiguate the
/// real layout from the buffer length (nokhwa's bindings mislabel biplanar
/// 4:2:0 as YUYV).
fn to_gray(buffer: &Buffer) -> Result<GrayFrame, String> {
    let resolution: Resolution = buffer.resolution();
    let layout = match buffer.source_frame_format() {
        FrameFormat::YUYV => FrameLayout::Yuyv,
        FrameFormat::NV12 => FrameLayout::Nv12,
        FrameFormat::GRAY => FrameLayout::Gray,
        FrameFormat::MJPEG => FrameLayout::Mjpeg,
        FrameFormat::RAWRGB => FrameLayout::Rgb,
        FrameFormat::RAWBGR => FrameLayout::Bgr,
    };
    auto_to_gray(
        layout,
        resolution.width() as usize,
        resolution.height() as usize,
        buffer.buffer(),
    )
}

/// The frame layouts a desktop camera can deliver, as labeled by the capture
/// backend. (No UYVY variant: nokhwa's `FrameFormat` cannot express it, so
/// the macOS path never sees one; the Linux portal backend offers YUY2/NV12/
/// BGRx only.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameLayout {
    /// Packed 4:2:2, luma at even byte offsets (`Y0 U0 Y1 V0 …`).
    Yuyv,
    /// Semi-planar 4:2:0: full-resolution luma plane, then interleaved chroma.
    Nv12,
    /// 8-bit grayscale (already luma).
    Gray,
    /// One baseline JPEG image per frame.
    Mjpeg,
    /// Packed RGB24.
    Rgb,
    /// Packed BGR24.
    Bgr,
}

/// Convert a raw frame to grayscale, inferring the row stride from the
/// buffer length (nokhwa does not report one).
///
/// nokhwa's AVFoundation bindings mislabel biplanar 4:2:0 (NV12,
/// `420v`/`420f`) buffers as YUYV — so the exact-length checks identify the
/// real layout from the byte count before the label is trusted: a tightly
/// packed YUYV frame holds `width*height*2` bytes, a tight NV12 frame
/// `width*height*3/2`. Padded single-plane rows are handled via
/// `len / height`; padded biplanar buffers are ambiguous from length alone
/// and are rejected with a clear error rather than decoded as garbage.
fn auto_to_gray(
    layout: FrameLayout,
    width: usize,
    height: usize,
    data: &[u8],
) -> Result<GrayFrame, String> {
    let len = data.len();
    let pixels = width
        .checked_mul(height)
        .ok_or_else(|| "frame geometry overflows".to_string())?;
    let tight_packed = pixels.checked_mul(2);
    let tight_planar = pixels.checked_mul(3).map(|v| v / 2);
    let tight_rgb = pixels.checked_mul(3);
    let geometry_error =
        || format!("unrecognized {layout:?} frame geometry: {width}x{height}, {len} bytes");
    match layout {
        FrameLayout::Yuyv => {
            if Some(len) == tight_packed {
                convert::yuyv_to_gray(width, height, width * 2, data)
            } else if Some(len) == tight_planar {
                // Biplanar 4:2:0 mislabeled as YUYV: luma plane comes first.
                convert::copy_luma_plane(width, height, width, data)
            } else if height > 0 && len.is_multiple_of(height) && len / height >= width * 2 {
                convert::yuyv_to_gray(width, height, len / height, data)
            } else {
                Err(geometry_error())
            }
        }
        FrameLayout::Nv12 => {
            if Some(len) == tight_planar || Some(len) == Some(pixels) {
                convert::copy_luma_plane(width, height, width, data)
            } else {
                // Padded biplanar buffers cannot be disambiguated from their
                // length alone (luma and chroma strides may differ).
                Err(geometry_error())
            }
        }
        FrameLayout::Gray => {
            if height > 0 && len.is_multiple_of(height) && len / height >= width {
                convert::copy_luma_plane(width, height, len / height, data)
            } else {
                Err(geometry_error())
            }
        }
        FrameLayout::Mjpeg => convert::mjpeg_to_gray(data),
        FrameLayout::Rgb | FrameLayout::Bgr => {
            let swapped = layout == FrameLayout::Bgr;
            if Some(len) == tight_rgb {
                convert::rgb_to_gray(width, height, width * 3, data, swapped)
            } else if height > 0 && len.is_multiple_of(height) && len / height >= width * 3 {
                convert::rgb_to_gray(width, height, len / height, data, swapped)
            } else {
                Err(geometry_error())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 2;
    const H: usize = 2;

    fn yuyv_frame() -> Vec<u8> {
        // Row 0: Y=10 U=90 Y=20 U=91; row 1: Y=30 U=92 Y=40 U=93.
        vec![10, 90, 20, 91, 30, 92, 40, 93]
    }

    #[test]
    fn auto_detects_tight_yuyv() {
        let frame = auto_to_gray(FrameLayout::Yuyv, W, H, &yuyv_frame()).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn auto_detects_nv12_mislabeled_as_yuyv() {
        // nokhwa-bindings-macos maps '420v' to FrameFormat::YUYV; a tight
        // NV12 buffer holds width*height*3/2 bytes (luma plane + half-size
        // chroma) and must be read as a luma plane, not as packed 4:2:2.
        // 2x2: 4 luma bytes + 2 chroma bytes = 6 = width*height*3/2.
        let mut data = vec![10, 20, 30, 40];
        data.extend_from_slice(&[200, 201]);
        let frame = auto_to_gray(FrameLayout::Yuyv, W, H, &data).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn auto_rejects_ambiguous_geometry() {
        // 5 bytes matches no tight layout and no whole-row stride.
        let data = vec![0u8; 5];
        assert!(auto_to_gray(FrameLayout::Yuyv, W, H, &data).is_err());
        assert!(auto_to_gray(FrameLayout::Nv12, W, H, &data).is_err());
    }

    #[test]
    fn auto_gray_accepts_padded_single_plane() {
        let stride = W + 2;
        let mut data = vec![0xEE; stride * H];
        data[0] = 10;
        data[1] = 20;
        data[stride] = 30;
        data[stride + 1] = 40;
        let frame = auto_to_gray(FrameLayout::Gray, W, H, &data).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }

    #[test]
    fn auto_yuyv_accepts_padded_rows() {
        let stride = W * 2 + 4;
        let mut data = vec![0xEE; stride * H];
        data[0] = 10;
        data[1] = 90;
        data[2] = 20;
        data[3] = 91;
        data[stride] = 30;
        data[stride + 1] = 92;
        data[stride + 2] = 40;
        data[stride + 3] = 93;
        let frame = auto_to_gray(FrameLayout::Yuyv, W, H, &data).unwrap();
        assert_eq!(frame.pixels, vec![10, 20, 30, 40]);
    }
}
