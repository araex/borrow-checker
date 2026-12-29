//! Linux camera capture for QR invitation import, via the XDG Camera portal
//! and GStreamer.
//!
//! Architecture:
//! ```text
//! scan worker thread              pump thread (owns the GStreamer pipeline)
//! ──────────────────              ──────────────────────────────────────────
//! open()
//!   ├─ (portal mode)              (spawned)
//!   │    zbus blocking:             ├─ gst::init()
//!   │    AccessCamera → Response    ├─ build pipeline:
//!   │    OpenPipeWireRemote → fd    │    pipewiresrc [fd=N]
//!   ├─ spawn pump thread ──fd──▶    │      → videoconvert
//!   └─ return LinuxCamera { rx }    │      → video/x-raw,format=GRAY8
//!                                   │      → appsink
//! scan loop                         ├─ pipeline.set_state(Playing)
//!   ├─ next_frame()                 ├─ loop {
//!   │    └─ rx.recv_timeout() ◀──channel─  ├─ appsink.try_pull_sample(100ms)
//!   └─ ...                          │    ├─ map buffer → GrayFrame → frame_tx
//! drop(LinuxCamera)                 │    └─ check stop_rx }
//!   └─ stop_tx.send(())             └─ pipeline.set_state(Null)
//! ```
//!
//! Why GStreamer and not pipewire-rs: GNOME Snapshot (via the aperture
//! crate) uses GStreamer's pipewiresrc for camera capture. All PipeWire
//! buffer negotiation happens in C inside the pipewiresrc plugin —
//! battle-tested by every GStreamer application. pipewire-rs was abandoned
//! after buffer negotiation consistently failed with
//! "error use input buffers: -22 (Invalid argument)" across every
//! combination of stream flags, format pods, and threading models.
//!
//! The Camera portal provides the permission grant and a PipeWire fd.
//! pipewiresrc's `fd` property connects through that fd; its `path` property
//! selects the camera node. In direct mode (BORROWCHECKER_CAMERA_DIRECT=1),
//! the portal is skipped and pipewiresrc connects to the session daemon.
//!
//! Frame format: the pipeline negotiates GRAY8 (grayscale) directly, so no
//! color conversion is needed — GStreamer's videoconvert handles format
//! conversion from whatever the camera offers (YUY2, NV12, MJPEG, ...).
//! Stride is read from the buffer's VideoInfo, not assumed tightly packed.
//!
//! Backpressure: appsink is configured with max-buffers=2, drop=true —
//! mirrors the bounded channel. The scan loop polls at its own pace via
//! try_pull_sample with a timeout, matching the FrameSource contract.

use std::os::unix::io::OwnedFd;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use super::super::{FrameSource, GrayFrame, ScanEvent};

/// How long [`LinuxCamera::next_frame`] waits for a frame before reporting
/// "no frame yet". Matches the appsink pull timeout.
const FRAME_POLL_TIMEOUT: Duration = Duration::from_millis(100);

/// Bounded frame channel capacity. Backpressure drops frames rather than
/// blocking — the scan loop polls at its own pace and stale frames are
/// worthless for QR scanning.
const FRAME_CHANNEL_CAPACITY: usize = 2;

/// Preferred capture geometry. GStreamer negotiates the actual size with
/// the camera; 640x480 is what UVC webcams universally support.
const REQUEST_WIDTH: i32 = 640;
const REQUEST_HEIGHT: i32 = 480;

/// A running camera capture session. Holds only `Send` types — the
/// GStreamer pipeline lives on the pump thread.
pub struct LinuxCamera {
    frame_rx: Receiver<Result<GrayFrame, String>>,
    stop_tx: std::sync::mpsc::Sender<()>,
    pump_handle: Option<JoinHandle<()>>,
}

impl FrameSource for LinuxCamera {
    fn next_frame(&mut self) -> Result<Option<GrayFrame>, String> {
        match self.frame_rx.recv_timeout(FRAME_POLL_TIMEOUT) {
            Ok(Ok(frame)) => Ok(Some(frame)),
            Ok(Err(error)) => Err(error),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err("camera pump thread exited unexpectedly".to_string())
            }
        }
    }
}

impl Drop for LinuxCamera {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
        if let Some(handle) = self.pump_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Open the camera and start capturing.
///
/// In portal mode (default), calls `org.freedesktop.portal.Camera` on the
/// session bus — AccessCamera shows the system permission dialog on first
/// use, then OpenPipeWireRemote returns a PipeWire fd. The fd is passed to
/// GStreamer's pipewiresrc via its `fd` property.
///
/// In direct mode (BORROWCHECKER_CAMERA_DIRECT=1), the portal is skipped
/// and pipewiresrc connects to the session PipeWire daemon directly.
/// Used for debugging.
pub fn open(sink: &dyn Fn(ScanEvent)) -> Result<LinuxCamera, String> {
    let direct = std::env::var("BORROWCHECKER_CAMERA_DIRECT").is_ok();
    let fd = if direct {
        tracing::debug!("skipping camera portal (BORROWCHECKER_CAMERA_DIRECT set)");
        None
    } else {
        sink(ScanEvent::Status(
            "Waiting for camera permission…".to_string(),
        ));
        Some(open_camera_portal()?)
    };

    let (frame_tx, frame_rx) = sync_channel(FRAME_CHANNEL_CAPACITY);
    let (stop_tx, stop_rx) = channel();

    let pump_handle = std::thread::Builder::new()
        .name("camera-pump".to_string())
        .spawn(move || pump_thread(fd, frame_tx, stop_rx))
        .map_err(|e| format!("spawning the camera pump thread failed: {e}"))?;

    sink(ScanEvent::Status(
        "Point the camera at the invite QR code".to_string(),
    ));

    Ok(LinuxCamera {
        frame_rx,
        stop_tx,
        pump_handle: Some(pump_handle),
    })
}

/// Call the XDG Camera portal via zbus blocking.
///
/// The portal uses the Request/Response pattern:
/// 1. Subscribe to the `Response` signal on a predicted Request path (using
///    a `handle_token` we generate), then call `AccessCamera` — this avoids
///    a race where a fast grant arrives before we subscribe.
/// 2. Wait for the `Response` signal (user interacts with the permission
///    dialog).
/// 3. Once granted, `OpenPipeWireRemote` returns the PipeWire fd.
///
/// Returns the PipeWire file descriptor the portal hands back via
/// SCM_RIGHTS.
fn open_camera_portal() -> Result<OwnedFd, String> {
    let connection = zbus::blocking::Connection::session()
        .map_err(|e| format!("connecting to the session bus failed: {e}"))?;

    // Build the predicted Request handle path. The portal constructs it as
    // /org/freedesktop/portal/desktop/request/{sender}/{token} where sender
    // is our unique bus name with ':' and '.' replaced by '_'.
    let unique_name = connection
        .unique_name()
        .ok_or_else(|| "connection has no unique bus name".to_string())?;
    let sender = unique_name
        .as_str()
        .trim_start_matches(':')
        .replace(['.', ':'], "_");
    let token = format!("bc{}", std::process::id());
    let handle_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

    // Subscribe to the Response signal BEFORE calling AccessCamera.
    let request_proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        handle_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .map_err(|e| format!("creating Request proxy failed: {e}"))?;

    let mut signal_iter = request_proxy
        .receive_signal("Response")
        .map_err(|e| format!("subscribing to Response signal failed: {e}"))?;

    // Call AccessCamera with our handle_token.
    let mut options: std::collections::HashMap<&str, zbus::zvariant::Value> =
        std::collections::HashMap::new();
    options.insert("handle_token", zbus::zvariant::Value::from(token.as_str()));

    connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Camera"),
            "AccessCamera",
            &options,
        )
        .map_err(|e| format!("calling AccessCamera failed: {e}"))?;

    // Block until the Response signal arrives (user interacts with dialog).
    let signal = signal_iter.next();
    let Some(signal) = signal else {
        return Err("Response signal stream ended unexpectedly".to_string());
    };

    let (response_code, _results): (
        u32,
        std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    ) = signal
        .body()
        .deserialize()
        .map_err(|e| format!("parsing Response signal failed: {e}"))?;

    if response_code != 0 {
        return Err(match response_code {
            1 => "camera access was cancelled".to_string(),
            2 => "camera access was denied".to_string(),
            other => format!("camera access failed with response code {other}"),
        });
    }

    // Access granted — open the PipeWire remote.
    let open_options: std::collections::HashMap<&str, zbus::zvariant::Value> =
        std::collections::HashMap::new();
    let reply = connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Camera"),
            "OpenPipeWireRemote",
            &open_options,
        )
        .map_err(|e| format!("calling OpenPipeWireRemote failed: {e}"))?;

    let (fd,): (zbus::zvariant::OwnedFd,) = reply
        .body()
        .deserialize()
        .map_err(|e| format!("parsing OpenPipeWireRemote reply failed: {e}"))?;

    Ok(fd.into())
}

/// The pump thread: owns the GStreamer pipeline for the lifetime of the
/// capture session. Pulls samples from appsink and forwards them through
/// the frame channel. Exits when `stop_rx` receives a signal.
fn pump_thread(
    fd: Option<OwnedFd>,
    frame_tx: SyncSender<Result<GrayFrame, String>>,
    stop_rx: Receiver<()>,
) {
    if let Err(error) = run_pipeline(fd, &frame_tx, &stop_rx) {
        let _ = frame_tx.try_send(Err(error));
    }
}

/// Build and run the GStreamer capture pipeline.
///
/// Pipeline: pipewiresrc → videoconvert → GRAY8 caps → appsink
///
/// Uses appsink pull mode (try_pull_sample) rather than signal callbacks —
/// this maps directly onto the synchronous FrameSource::next_frame contract
/// and needs no GLib main loop.
fn run_pipeline(
    fd: Option<OwnedFd>,
    frame_tx: &SyncSender<Result<GrayFrame, String>>,
    stop_rx: &Receiver<()>,
) -> Result<(), String> {
    gst::init().map_err(|e| format!("initializing GStreamer failed: {e}"))?;

    // Build the pipeline. pipewiresrc connects via the portal fd (if
    // provided) or the session daemon (direct mode).
    let pipeline = gst::Pipeline::new();

    let source = gst::ElementFactory::make("pipewiresrc")
        .property("client-name", "borrowchecker")
        .build()
        .map_err(|e| format!("creating pipewiresrc failed: {e}"))?;

    // NOTE: the portal fd must stay open until the pipeline is stopped.
    // pipewiresrc dups it (fcntl F_DUPFD_CLOEXEC) at *connect* time — when the
    // pipeline leaves Ready — not when the property is set, and it never takes
    // ownership of the fd we pass. Binding by reference keeps the `fd`
    // parameter (and thus the OwnedFd) alive until run_pipeline returns, i.e.
    // past set_state(Null). Moving it into an `if let` binding would drop it
    // here, closing the fd before the connect: the fd number is then typically
    // reused (pw_thread_loop_new/pw_context_new inside pipewiresrc itself open
    // eventfds and dlopen SPA plugins), so the connect would dup a random
    // kernel object and corrupt PipeWire's internal state — seen as
    // 'source->loop == &impl->loop' failed in spa loop.c remove_from_poll().
    if let Some(f) = fd.as_ref() {
        use std::os::unix::io::AsRawFd;
        source.set_property("fd", f.as_raw_fd());
        tracing::debug!("pipewiresrc using portal fd");
    } else {
        tracing::debug!("pipewiresrc using session daemon (direct mode)");
    }

    // Optional node target for debugging.
    if let Ok(target) = std::env::var("BORROWCHECKER_CAMERA_NODE") {
        source.set_property("target-object", target.as_str());
        tracing::debug!(target, "pipewiresrc target-object set");
    }

    let convert = gst::ElementFactory::make("videoconvert")
        .build()
        .map_err(|e| format!("creating videoconvert failed: {e}"))?;

    let capsfilter = gst::ElementFactory::make("capsfilter")
        .property(
            "caps",
            gst::Caps::builder("video/x-raw")
                .field("format", "GRAY8")
                .field("width", REQUEST_WIDTH)
                .field("height", REQUEST_HEIGHT)
                .build(),
        )
        .build()
        .map_err(|e| format!("creating capsfilter failed: {e}"))?;

    let appsink = gst_app::AppSink::builder()
        .max_buffers(FRAME_CHANNEL_CAPACITY as u32)
        .drop(true)
        .build();

    pipeline
        .add_many([&source, &convert, &capsfilter, appsink.upcast_ref()])
        .map_err(|e| format!("adding elements to pipeline failed: {e}"))?;

    gst::Element::link_many([&source, &convert, &capsfilter, appsink.upcast_ref()])
        .map_err(|e| format!("linking pipeline elements failed: {e}"))?;

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| format!("starting pipeline failed: {e}"))?;

    tracing::debug!("camera pipeline started");

    // Pull loop: try_pull_sample returns None on timeout, Some on frame.
    // Check the stop channel and EOS between pulls.
    let pull_timeout = gst::ClockTime::from_mseconds(FRAME_POLL_TIMEOUT.as_millis() as u64);
    loop {
        if stop_rx.try_recv().is_ok() {
            tracing::debug!("stop signal received, shutting down pipeline");
            break;
        }

        if appsink.is_eos() {
            let _ = frame_tx.try_send(Err("camera stream ended (EOS)".to_string()));
            break;
        }

        match appsink.try_pull_sample(pull_timeout) {
            Some(sample) => {
                let result = sample_to_gray_frame(&sample);
                // Backpressure: drop if the scan loop is busy.
                let _ = frame_tx.try_send(result);
            }
            None => {
                // Timeout — no frame available yet. Normal while hunting.
            }
        }
    }

    let _ = pipeline.set_state(gst::State::Null);
    tracing::debug!("camera pipeline stopped");
    Ok(())
}

/// Convert a GStreamer sample to a grayscale frame.
///
/// Reads the actual stride from the buffer's video meta — GStreamer may pad
/// rows, so assuming stride == width would produce corrupted frames.
fn sample_to_gray_frame(sample: &gst::Sample) -> Result<GrayFrame, String> {
    let caps = sample
        .caps()
        .ok_or_else(|| "sample has no caps".to_string())?;
    let structure = caps
        .structure(0)
        .ok_or_else(|| "caps have no structure".to_string())?;

    let width = structure
        .get::<i32>("width")
        .map_err(|e| format!("reading width from caps failed: {e}"))?;
    let height = structure
        .get::<i32>("height")
        .map_err(|e| format!("reading height from caps failed: {e}"))?;

    let buffer = sample
        .buffer()
        .ok_or_else(|| "sample has no buffer".to_string())?;
    let map = buffer
        .map_readable()
        .map_err(|e| format!("mapping buffer failed: {e}"))?;

    // GRAY8 is single-plane; stride may be padded. Read it from the video
    // meta if present, otherwise compute from the mapped size.
    let stride =
        video_stride(buffer, width as usize).unwrap_or_else(|| map.size() / height.max(1) as usize);

    let width = width as usize;
    let height = height as usize;
    if width == 0 || height == 0 {
        return Err("frame has zero width or height".to_string());
    }
    if map.size() < stride * height {
        return Err(format!(
            "buffer holds {} bytes but {width}x{height} at stride {stride} needs {}",
            map.size(),
            stride * height
        ));
    }

    // Copy rows respecting stride — same pattern as convert::copy_luma_plane.
    let mut pixels = vec![0u8; width * height];
    for y in 0..height {
        let row = &map.as_slice()[y * stride..y * stride + width];
        pixels[y * width..(y + 1) * width].copy_from_slice(row);
    }

    GrayFrame::new(width, height, pixels)
}

/// Read the row stride from the buffer's GstVideoMeta, if present.
fn video_stride(buffer: &gst::BufferRef, width: usize) -> Option<usize> {
    let meta = buffer.meta::<gstreamer_video::VideoMeta>()?;
    let strides = meta.stride();
    let stride = strides.first().copied()? as usize;
    if stride >= width { Some(stride) } else { None }
}
