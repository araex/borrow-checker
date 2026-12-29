//! QR invitation import — the scan side (spec: features.md "QR onboarding",
//! user-flows.md flow 9 `config.imported`).
//!
//! The pipeline is platform-independent: a [`FrameSource`] yields grayscale
//! camera frames, [`decode_qr_payload`] finds a QR code in a frame, and
//! [`run_scan_loop`] drives the capture→decode loop on a worker thread,
//! reporting [`ScanEvent`]s through a sink. The platform camera lives behind
//! the [`FrameSource`] trait (`scan/camera_android.rs` on Android,
//! `scan/camera_desktop.rs` on macOS and Linux). The decoded payload bytes go to
//! [`crate::invitation::decode_invitation`], which returns the same
//! `BackendConfig` the setup form produces.
//!
//! Payloads are secrets (the QR image is the secret) and are never logged.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
mod camera_android;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod camera_desktop;

/// How often a frame is run through the QR decoder. Capture runs faster;
/// decoding is the expensive step.
const DECODE_INTERVAL: Duration = Duration::from_millis(200);
/// Preview frames are downsampled to at most this width before being sent to
/// the UI (the preview is for aiming the camera, not for decoding).
const PREVIEW_MAX_WIDTH: usize = 480;
/// When no frame is available, the loop sleeps this long before re-polling.
const EMPTY_POLL_SLEEP: Duration = Duration::from_millis(30);

/// An 8-bit grayscale frame, row-major (`pixels[y * width + x]`).
///
/// Grayscale is what QR decoding needs, and the Y plane of the camera's
/// YUV_420_888 output already is a grayscale image — no color conversion
/// anywhere in the pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrayFrame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl GrayFrame {
    pub fn new(width: usize, height: usize, pixels: Vec<u8>) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("frame has zero width or height".to_string());
        }
        if pixels.len() != width * height {
            return Err(format!(
                "frame pixel count {} does not match {width}x{height}",
                pixels.len()
            ));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Nearest-neighbor downsample so the long side is at most `max_width`.
    /// Returns a clone when the frame is already small enough.
    pub fn downsampled(&self, max_width: usize) -> Self {
        if self.width <= max_width {
            return self.clone();
        }
        let factor = self.width.div_ceil(max_width);
        let width = self.width / factor;
        let height = self.height / factor;
        let mut pixels = vec![0u8; width * height];
        for y in 0..height {
            for x in 0..width {
                pixels[y * width + x] = self.pixels[(y * factor) * self.width + x * factor];
            }
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Rotate the frame clockwise by `degrees` (0/90/180/270); other values
    /// are treated as 0. Used to show the preview upright per the camera
    /// sensor's mounting orientation. Decoding does not need this — QR
    /// detection is invariant under 90° rotations.
    pub fn rotated(&self, degrees: u32) -> Self {
        match degrees % 360 {
            90 => self.rotated_cw90(),
            180 => self.rotated_cw90().rotated_cw90(),
            270 => self.rotated_cw90().rotated_cw90().rotated_cw90(),
            _ => self.clone(),
        }
    }

    fn rotated_cw90(&self) -> Self {
        let (w, h) = (self.width, self.height);
        let mut pixels = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                // CW90: new(x', y') = old(y', h - 1 - x'), new size is h × w.
                pixels[x * h + (h - 1 - y)] = self.pixels[y * w + x];
            }
        }
        Self {
            width: h,
            height: w,
            pixels,
        }
    }
}

/// Decode the first QR code found in `frame`; returns its payload bytes.
///
/// Returns `None` when no code is visible or none decodes — an ordinary
/// outcome while the camera is hunting, not an error.
pub fn decode_qr_payload(frame: &GrayFrame) -> Option<Vec<u8>> {
    let mut image =
        rqrr::PreparedImage::prepare_from_greyscale(frame.width, frame.height, |x, y| {
            frame.pixels[y * frame.width + x]
        });
    for grid in image.detect_grids() {
        if let Ok((_, text)) = grid.decode() {
            return Some(text.into_bytes());
        }
    }
    None
}

/// A platform camera as a frame source. Implementations must not block
/// indefinitely in [`FrameSource::next_frame`]: the scan loop polls the stop
/// flag between calls, so a stuck source would make cancel unresponsive.
pub trait FrameSource: Send {
    /// The next frame, `Ok(None)` when none is available yet, or `Err` on a
    /// capture failure (the loop reports it as [`ScanEvent::Failed`] and
    /// stops).
    fn next_frame(&mut self) -> Result<Option<GrayFrame>, String>;
    /// Degrees clockwise to rotate the sensor image upright for the preview
    /// (the sensor's mounting orientation, e.g. 90 on most phones).
    fn upright_rotation(&self) -> u32 {
        0
    }
}

/// Events the scan loop reports, in order. All carry plain data; applying
/// them to the UI happens on the UI thread (see the shell's scan pump).
#[derive(Debug)]
pub enum ScanEvent {
    /// Transient status line for the scan overlay ("Starting camera…").
    Status(String),
    /// A downsampled, upright preview frame.
    Preview(GrayFrame),
    /// A QR payload was decoded; the loop stops after sending this.
    Decoded(Vec<u8>),
    /// Capture failed; the loop stops after sending this.
    Failed(String),
}

/// Run the capture→decode loop on the calling thread until a payload is
/// decoded, capture fails, or `stop` is set.
///
/// `sink` receives every event synchronously; in the app it forwards into a
/// channel that the UI thread pumps (the shell must not touch its `Rc` core
/// from this worker thread).
pub fn run_scan_loop(source: &mut dyn FrameSource, sink: &dyn Fn(ScanEvent), stop: &AtomicBool) {
    let rotation = source.upright_rotation();
    // Decode the first frame immediately rather than after one interval.
    let mut last_decode = Instant::now() - DECODE_INTERVAL;
    while !stop.load(Ordering::Relaxed) {
        match source.next_frame() {
            Ok(Some(frame)) => {
                sink(ScanEvent::Preview(
                    frame.downsampled(PREVIEW_MAX_WIDTH).rotated(rotation),
                ));
                if last_decode.elapsed() >= DECODE_INTERVAL {
                    last_decode = Instant::now();
                    if let Some(payload) = decode_qr_payload(&frame) {
                        sink(ScanEvent::Decoded(payload));
                        return;
                    }
                }
            }
            Ok(None) => std::thread::sleep(EMPTY_POLL_SLEEP),
            Err(error) => {
                sink(ScanEvent::Failed(error));
                return;
            }
        }
    }
}

/// Start a platform scan session on a new worker thread: resolve the frame
/// source (on Android this includes the runtime camera-permission flow,
/// reported as [`ScanEvent::Status`]), then run the loop. Failures to start
/// are reported as [`ScanEvent::Failed`] through `sink`, so the caller always
/// gets a thread handle and never a synchronous error. `Ok(None)` from the
/// source resolution means the user cancelled while the permission dialog
/// was up — the thread exits silently.
pub fn start_platform_scan(
    sink: impl Fn(ScanEvent) + Send + 'static,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || match platform_frame_source(&sink, &stop) {
        Ok(Some(mut source)) => run_scan_loop(source.as_mut(), &sink, &stop),
        Ok(None) => {}
        Err(error) => sink(ScanEvent::Failed(error)),
    })
}

/// Capture the app's VM and activity pointers for JNI calls (camera
/// permission, Android Keystore secret store). Android only; called from
/// `android_main` before the Slint backend init consumes the app handle.
#[cfg(target_os = "android")]
pub fn init_android(app: &slint::android::AndroidApp) {
    crate::android_jni::init_app(app.vm_as_ptr(), app.activity_as_ptr());
}

#[cfg(target_os = "android")]
fn platform_frame_source(
    sink: &dyn Fn(ScanEvent),
    stop: &AtomicBool,
) -> Result<Option<Box<dyn FrameSource>>, String> {
    #[cfg(debug_assertions)]
    if let Some(source) = test_frame_source() {
        return Ok(Some(source));
    }
    camera_android::open_with_permission(sink, stop)
        .map(|camera| camera.map(|c| Box::new(c) as Box<dyn FrameSource>))
}

#[cfg(not(target_os = "android"))]
fn platform_frame_source(
    sink: &dyn Fn(ScanEvent),
    stop: &AtomicBool,
) -> Result<Option<Box<dyn FrameSource>>, String> {
    #[cfg(debug_assertions)]
    if let Some(source) = test_frame_source() {
        return Ok(Some(source));
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        camera_desktop::open_with_permission(sink, stop)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (sink, stop);
        Err("QR scanning is not available on this platform yet.".to_string())
    }
}

/// Would a scan session have a camera to use right now? Drives the scan
/// button's visibility: true where a capture backend is compiled in
/// (Android, macOS, Linux), and on debug builds of other platforms also
/// when a test frame source is installed (so host UI tests can exercise the
/// scan flow). Hardware presence is checked when a session starts, not
/// here — the button stays visible on camera-less machines and the session
/// fails fast with a clear error, like on Android.
pub fn capture_available() -> bool {
    #[cfg(any(target_os = "android", target_os = "macos", target_os = "linux"))]
    {
        true
    }
    #[cfg(all(
        not(any(target_os = "android", target_os = "macos", target_os = "linux")),
        debug_assertions
    ))]
    {
        TEST_SOURCE.lock().unwrap().is_some()
    }
    #[cfg(all(
        not(any(target_os = "android", target_os = "macos", target_os = "linux")),
        not(debug_assertions)
    ))]
    {
        false
    }
}

// --- Debug-only frame-source injection (host UI tests) ---------------------

#[cfg(debug_assertions)]
type TestSourceSlot = Arc<Mutex<Box<dyn FrameSource>>>;

#[cfg(debug_assertions)]
static TEST_SOURCE: Mutex<Option<TestSourceSlot>> = Mutex::new(None);

/// Install a fake frame source that the next platform scan sessions use
/// instead of a camera. Debug builds only; the shell's UI tests use this to
/// drive the whole import flow without camera hardware.
#[cfg(debug_assertions)]
pub fn install_test_frame_source(source: Box<dyn FrameSource>) {
    *TEST_SOURCE.lock().unwrap() = Some(Arc::new(Mutex::new(source)));
}

/// Remove the installed fake frame source, if any.
#[cfg(debug_assertions)]
pub fn clear_test_frame_source() {
    *TEST_SOURCE.lock().unwrap() = None;
}

#[cfg(debug_assertions)]
fn test_frame_source() -> Option<Box<dyn FrameSource>> {
    TEST_SOURCE
        .lock()
        .unwrap()
        .as_ref()
        .map(|shared| Box::new(SharedTestSource(shared.clone())) as Box<dyn FrameSource>)
}

#[cfg(debug_assertions)]
struct SharedTestSource(Arc<Mutex<Box<dyn FrameSource>>>);

#[cfg(debug_assertions)]
impl FrameSource for SharedTestSource {
    fn next_frame(&mut self) -> Result<Option<GrayFrame>, String> {
        self.0.lock().unwrap().next_frame()
    }

    fn upright_rotation(&self) -> u32 {
        self.0.lock().unwrap().upright_rotation()
    }
}

/// Render `payload` as a QR code into a grayscale frame (quiet zone included,
/// `scale` pixels per module). Debug builds only: used by tests to feed the
/// decode pipeline without camera hardware.
#[cfg(debug_assertions)]
pub fn render_qr_gray_for_test(payload: &[u8], scale: usize) -> GrayFrame {
    let code = qrcode::QrCode::with_error_correction_level(payload, qrcode::EcLevel::M)
        .expect("payload fits in a QR code");
    let modules = code.width();
    let quiet = 4usize;
    let size = (modules + 2 * quiet) * scale;
    let colors = code.to_colors();
    let mut pixels = vec![255u8; size * size];
    for y in 0..modules {
        for x in 0..modules {
            if colors[y * modules + x] == qrcode::Color::Dark {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = (y + quiet) * scale + dy;
                        let py = (x + quiet) * scale + dx;
                        pixels[px * size + py] = 0;
                    }
                }
            }
        }
    }
    GrayFrame {
        width: size,
        height: size,
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::mpsc;

    use super::*;

    const PAYLOAD: &[u8] =
        b"BC2{\"b\":\"git\",\"url\":\"https://example.com/r.git\",\"token\":\"test-pat\"}";

    struct FakeSource {
        frames: VecDeque<Result<Option<GrayFrame>, String>>,
        rotation: u32,
        /// Sleep before each frame, so tests can space frames past the
        /// decode interval (the loop throttles decoding by time).
        delay: Duration,
    }

    impl FakeSource {
        fn yielding(frames: Vec<Result<Option<GrayFrame>, String>>) -> Self {
            Self {
                frames: frames.into(),
                rotation: 0,
                delay: Duration::ZERO,
            }
        }
    }

    impl FrameSource for FakeSource {
        fn next_frame(&mut self) -> Result<Option<GrayFrame>, String> {
            std::thread::sleep(self.delay);
            self.frames.pop_front().unwrap_or(Ok(None))
        }

        fn upright_rotation(&self) -> u32 {
            self.rotation
        }
    }

    fn blank_frame() -> GrayFrame {
        GrayFrame::new(64, 64, vec![255; 64 * 64]).unwrap()
    }

    #[test]
    fn decodes_a_rendered_qr_payload() {
        let frame = render_qr_gray_for_test(PAYLOAD, 6);
        assert_eq!(decode_qr_payload(&frame), Some(PAYLOAD.to_vec()));
    }

    #[test]
    fn blank_frame_has_no_payload() {
        assert_eq!(decode_qr_payload(&blank_frame()), None);
    }

    #[test]
    fn rotated_qr_still_decodes() {
        // QR detection is invariant under 90° rotations: a phone held in any
        // orientation must scan the same code.
        let frame = render_qr_gray_for_test(PAYLOAD, 6).rotated(90);
        assert_eq!(decode_qr_payload(&frame), Some(PAYLOAD.to_vec()));
    }

    #[test]
    fn downsample_preserves_size_invariants() {
        let frame = render_qr_gray_for_test(PAYLOAD, 6);
        let small = frame.downsampled(PREVIEW_MAX_WIDTH);
        assert!(small.width <= PREVIEW_MAX_WIDTH);
        assert_eq!(small.pixels.len(), small.width * small.height);
        // Already small enough: unchanged.
        let tiny = blank_frame().downsampled(PREVIEW_MAX_WIDTH);
        assert_eq!(tiny, blank_frame());
    }

    #[test]
    fn rotation_swaps_dimensions() {
        let frame = GrayFrame::new(4, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let rotated = frame.rotated(90);
        assert_eq!((rotated.width, rotated.height), (2, 4));
        // CW90: new(x', y') = old(y', h - 1 - x').
        assert_eq!(rotated.pixels, vec![5, 1, 6, 2, 7, 3, 8, 4]);
        assert_eq!(frame.rotated(360), frame);
        assert_eq!(frame.rotated(180).rotated(180), frame);
    }

    #[test]
    fn loop_decodes_and_stops_after_payload() {
        let qr = render_qr_gray_for_test(PAYLOAD, 6);
        // The first frame is always decoded (the loop starts with the
        // interval already elapsed), so the QR must be first here.
        let mut source = FakeSource::yielding(vec![
            Ok(Some(qr.clone())),
            // Would loop forever if Decoded did not stop the loop.
            Ok(Some(qr.clone())),
            Ok(Some(qr)),
        ]);
        let (tx, rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        run_scan_loop(&mut source, &move |event| tx.send(event).unwrap(), &stop);
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        let decoded = events
            .iter()
            .find_map(|e| match e {
                ScanEvent::Decoded(payload) => Some(payload.clone()),
                _ => None,
            })
            .expect("a Decoded event");
        assert_eq!(decoded, PAYLOAD.to_vec());
        assert!(
            events.iter().any(|e| matches!(e, ScanEvent::Preview(_))),
            "preview frames are reported"
        );
        // The loop stopped at the decode: the later frames were never consumed.
        assert_eq!(source.frames.len(), 2);
    }

    #[test]
    fn loop_decodes_a_later_frame_once_the_interval_has_passed() {
        // Frames arriving faster than the decode interval are not all
        // decoded; once the interval has passed, the next frame is.
        let qr = render_qr_gray_for_test(PAYLOAD, 6);
        let mut source = FakeSource::yielding(vec![Ok(Some(blank_frame())), Ok(Some(qr))]);
        source.delay = DECODE_INTERVAL + Duration::from_millis(50);
        let (tx, rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        run_scan_loop(&mut source, &move |event| tx.send(event).unwrap(), &stop);
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(
            events.iter().any(|e| matches!(e, ScanEvent::Decoded(_))),
            "the QR frame arriving after the interval decodes"
        );
    }

    #[test]
    fn loop_reports_capture_failure() {
        let mut source = FakeSource::yielding(vec![Err("camera disconnected".to_string())]);
        let (tx, rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        run_scan_loop(&mut source, &move |event| tx.send(event).unwrap(), &stop);
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        assert!(matches!(
            events.as_slice(),
            [ScanEvent::Failed(message)] if message == "camera disconnected"
        ));
    }

    #[test]
    fn loop_honors_the_stop_flag() {
        // A source that never yields a frame would spin forever; the stop
        // flag must end the loop.
        let mut source = FakeSource::yielding(vec![]);
        let stop = AtomicBool::new(true);
        let (tx, rx) = mpsc::channel();
        run_scan_loop(&mut source, &move |event| tx.send(event).unwrap(), &stop);
        assert_eq!(rx.try_iter().count(), 0, "no events after immediate stop");
    }

    #[test]
    fn loop_applies_upright_rotation_to_preview_only() {
        let qr = render_qr_gray_for_test(PAYLOAD, 6);
        let mut source = FakeSource::yielding(vec![Ok(Some(qr.clone()))]);
        source.rotation = 90;
        let (tx, rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        run_scan_loop(&mut source, &move |event| tx.send(event).unwrap(), &stop);
        let events: Vec<ScanEvent> = rx.try_iter().collect();
        let preview = events
            .iter()
            .find_map(|e| match e {
                ScanEvent::Preview(frame) => Some(frame.clone()),
                _ => None,
            })
            .expect("a Preview event");
        // Preview is rotated upright and downsampled; the decoded payload is
        // unaffected by the rotation.
        assert_eq!((preview.width, preview.height), (qr.height, qr.width));
        assert!(preview.width <= PREVIEW_MAX_WIDTH || qr.width <= PREVIEW_MAX_WIDTH);
        assert!(events.iter().any(|e| matches!(e, ScanEvent::Decoded(_))));
    }
}
