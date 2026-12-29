//! Desktop camera capture for QR invitation import (macOS and Linux).
//!
//! The pipeline in [`super`] is platform-independent; this module provides
//! the desktop [`FrameSource`] implementations behind one entry point,
//! mirroring `camera_android` on Android. macOS captures through
//! AVFoundation via the nokhwa crate; Linux captures through the XDG Camera
//! portal (permission grant + PipeWire fd) and GStreamer's pipewiresrc
//! (the same approach GNOME Snapshot uses). Frame-layout conversion lives
//! in [`convert`], used by the macOS backend; the Linux GStreamer pipeline
//! negotiates GRAY8 directly so no manual conversion is needed there.

use std::sync::atomic::AtomicBool;

use super::{FrameSource, ScanEvent};

mod convert;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

/// Open the platform desktop camera, after ensuring any required permission.
///
/// Returns `Ok(None)` when the scan was cancelled while a permission dialog
/// was up (macOS); `Err` on denial, timeout, or camera failure.
pub fn open_with_permission(
    sink: &dyn Fn(ScanEvent),
    stop: &AtomicBool,
) -> Result<Option<Box<dyn FrameSource>>, String> {
    #[cfg(target_os = "macos")]
    {
        macos::open_with_permission(sink, stop)
            .map(|camera| camera.map(|c| Box::new(c) as Box<dyn FrameSource>))
    }
    #[cfg(target_os = "linux")]
    {
        // The Camera portal shows the system permission dialog; the user's
        // grant is the gate. GStreamer's pipewiresrc handles capture. No
        // flatpak --device=all needed. `stop` is unused here — the scan
        // loop checks it between next_frame() calls.
        let _ = stop;
        linux::open(sink).map(|camera| Some(Box::new(camera) as Box<dyn FrameSource>))
    }
}
