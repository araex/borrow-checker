//! Desktop camera capture for QR invitation import (macOS and Linux).
//!
//! The pipeline in [`super`] is platform-independent; this module provides
//! the desktop [`FrameSource`] implementations behind one entry point,
//! mirroring `camera_android` on Android. macOS captures through
//! AVFoundation via the nokhwa crate; Linux captures through V4L2 with
//! hand-rolled ioctls (see the `linux` module docs for why not the `v4l`
//! crate). Frame-layout conversion lives in [`convert`], shared by both.

use std::sync::atomic::AtomicBool;

use super::{FrameSource, ScanEvent};

mod convert;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod v4l2;
#[cfg(target_os = "linux")]
mod v4l2_bindings;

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
        // V4L2 has no runtime permission flow; the sandbox (flatpak
        // --device=all) is the gate. `stop` is unused here.
        let _ = stop;
        linux::open(sink).map(|camera| Some(Box::new(camera) as Box<dyn FrameSource>))
    }
}
