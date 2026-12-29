//! Linux camera capture for QR invitation import, via V4L2 ioctls directly
//! on /dev/video* (single-planar mmap streaming).
//!
//! Why hand-rolled instead of the `v4l` crate (what nokhwa uses on Linux):
//! `v4l` generates its bindings with bindgen at build time, which needs
//! libclang and the kernel UAPI headers — neither exists in the flatpak SDK
//! (org.freedesktop.Sdk 26.08 ships no libclang, and the LLVM SDK
//! extensions skip the 26.08 branch), so a v4l-based build cannot be
//! vendored into this repo's offline flatpak build. The V4L2 kernel ABI is
//! stable, so this module uses the pregenerated bindings in
//! `v4l2_bindings.rs` plus ioctl codes computed in `v4l2.rs` and
//! cross-checked there against C-compiled truth.
//!
//! Scope: single-planar capture with mmap streaming, which is what UVC
//! webcams expose. Multiplanar-only devices and read()/write() I/O are
//! rejected with clear errors. There is no runtime permission flow on
//! Linux; the sandbox is the gate (flatpak `--device=all`).
//!
//! The device is opened with `O_NONBLOCK` and every frame wait goes through
//! `poll()` with a timeout, so [`FrameSource::next_frame`] never blocks
//! indefinitely — the scan loop's stop flag stays responsive.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, RawFd};

use super::super::{FrameSource, GrayFrame, ScanEvent};
use super::convert;
use super::v4l2::*;
use super::v4l2_bindings::{
    v4l2_buffer, v4l2_capability, v4l2_fmtdesc, v4l2_format, v4l2_pix_format, v4l2_requestbuffers,
};

/// How long [`LinuxCamera::next_frame`] waits for a frame before reporting
/// "no frame yet".
const FRAME_POLL_TIMEOUT_MS: libc::c_int = 100;
/// How many capture buffers to request from the driver.
const BUFFER_COUNT: u32 = 4;
/// Preferred stream geometry; the driver adjusts to the nearest supported
/// size and the adjusted values are read back from `VIDIOC_S_FMT`.
const REQUEST_WIDTH: u32 = 640;
const REQUEST_HEIGHT: u32 = 480;

/// Pixel formats this backend can convert to grayscale, in preference
/// order: packed/planar YUV first (trivial luma extraction), then MJPEG
/// (JPEG decode per frame), then raw RGB.
const FORMAT_PREFERENCE: &[u32] = &[
    V4L2_PIX_FMT_YUYV,
    V4L2_PIX_FMT_UYVY,
    V4L2_PIX_FMT_NV12,
    V4L2_PIX_FMT_GREY,
    V4L2_PIX_FMT_MJPEG,
    V4L2_PIX_FMT_RGB24,
    V4L2_PIX_FMT_BGR24,
];

/// One mmap'ed capture buffer.
struct Mapping {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping is owned by the camera that created it and is only
// accessed from the scan worker thread that owns the camera; it is unmapped
// in that camera's Drop.
unsafe impl Send for Mapping {}

/// The negotiated stream geometry.
struct NegotiatedFormat {
    pixelformat: u32,
    width: usize,
    height: usize,
    /// Bytes per row (luma plane for NV12); meaningless for MJPEG.
    stride: usize,
}

/// A running V4L2 capture session on one /dev/video* node.
pub struct LinuxCamera {
    /// Keeps the fd alive; all ioctls go through it.
    file: File,
    buffers: Vec<Mapping>,
    format: NegotiatedFormat,
}

/// Open the first usable capture device and start streaming.
pub fn open(sink: &dyn Fn(ScanEvent)) -> Result<LinuxCamera, String> {
    let file = find_capture_device()?;
    let format = negotiate_format(&file)?;
    let buffers = request_buffers(&file)?;
    stream_on(&file)?;
    sink(ScanEvent::Status(
        "Point the camera at the invite QR code".to_string(),
    ));
    Ok(LinuxCamera {
        file,
        buffers,
        format,
    })
}

impl LinuxCamera {
    fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// Convert one dequeued buffer to a grayscale frame per the negotiated
    /// pixel format.
    fn convert_frame(&self, data: &[u8]) -> Result<GrayFrame, String> {
        let (width, height, stride) = (self.format.width, self.format.height, self.format.stride);
        match self.format.pixelformat {
            V4L2_PIX_FMT_YUYV => convert::yuyv_to_gray(width, height, stride, data),
            V4L2_PIX_FMT_UYVY => convert::uyvy_to_gray(width, height, stride, data),
            V4L2_PIX_FMT_NV12 | V4L2_PIX_FMT_GREY => {
                convert::copy_luma_plane(width, height, stride, data)
            }
            V4L2_PIX_FMT_MJPEG => convert::mjpeg_to_gray(data),
            V4L2_PIX_FMT_RGB24 => convert::rgb_to_gray(width, height, stride, data, false),
            V4L2_PIX_FMT_BGR24 => convert::rgb_to_gray(width, height, stride, data, true),
            other => Err(format!(
                "unsupported camera pixel format {}",
                fourcc_string(other)
            )),
        }
    }
}

impl FrameSource for LinuxCamera {
    fn next_frame(&mut self) -> Result<Option<GrayFrame>, String> {
        // Wait for a dequeuable buffer; O_NONBLOCK makes DQBUF return
        // EAGAIN instead of blocking if the poll was optimistic.
        let mut pfd = libc::pollfd {
            fd: self.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd is a valid pollfd for the live camera fd.
        let ready = unsafe { libc::poll(&mut pfd, 1, FRAME_POLL_TIMEOUT_MS) };
        if ready < 0 {
            return Err(last_os_error("polling the camera"));
        }
        if ready == 0 {
            return Ok(None);
        }
        // SAFETY: zeroed is a valid bit pattern for this C struct; the
        // ioctl fills it through the live fd.
        let mut buf: v4l2_buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        // SAFETY: buf is a valid v4l2_buffer for the live fd.
        let ret = unsafe { libc::ioctl(self.fd(), VIDIOC_DQBUF, &mut buf) };
        if ret < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EAGAIN) {
                return Ok(None);
            }
            return Err(format!("dequeuing a camera frame failed: {error}"));
        }
        let mapping = self
            .buffers
            .get(buf.index as usize)
            .ok_or_else(|| "the camera returned an unknown buffer index".to_string())?;
        // SAFETY: the mapping is live (owned by self) and the slice length
        // is clamped to the mapping length.
        let data = unsafe {
            std::slice::from_raw_parts(mapping.ptr, (buf.bytesused as usize).min(mapping.len))
        };
        let frame = self.convert_frame(data);
        // Requeue the buffer regardless of the conversion outcome.
        // SAFETY: buf is the dequeued buffer, valid to requeue on the fd.
        let ret = unsafe { libc::ioctl(self.fd(), VIDIOC_QBUF, &mut buf) };
        if ret < 0 {
            return Err(last_os_error("requeueing a camera buffer"));
        }
        frame.map(Some)
    }
}

impl Drop for LinuxCamera {
    fn drop(&mut self) {
        // Best effort: stop streaming, then unmap. The File closes the fd
        // on drop, which releases any remaining driver resources.
        let mut type_: libc::c_int = V4L2_BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
        // SAFETY: type_ is a valid buf-type pointer for the live fd.
        unsafe {
            libc::ioctl(self.fd(), VIDIOC_STREAMOFF, &mut type_);
        }
        for mapping in &self.buffers {
            // SAFETY: each mapping was created by mmap in request_buffers
            // and is unmapped exactly once here.
            unsafe {
                libc::munmap(mapping.ptr as *mut libc::c_void, mapping.len);
            }
        }
    }
}

/// Find the first /dev/video* node that is a single-planar streaming
/// capture device. Metadata nodes (which modern UVC drivers expose next to
/// the capture node) are skipped via the device_caps check.
fn find_capture_device() -> Result<File, String> {
    let mut saw_video_node = false;
    let mut last_reason = String::new();
    for n in 0..64 {
        let path = format!("/dev/video{n}");
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(_) => continue,
        };
        saw_video_node = true;
        match query_caps(&file) {
            Ok(caps) => match unusable_reason(&caps) {
                None => return Ok(file),
                Some(reason) => last_reason = format!("{path}: {reason}"),
            },
            Err(error) => last_reason = format!("{path}: {error}"),
        }
    }
    if !saw_video_node {
        Err("No camera was found — connect a camera to scan an invite code.".to_string())
    } else {
        Err(format!("No usable camera found: {last_reason}"))
    }
}

/// The capabilities that describe this exact node: device_caps when the
/// driver provides them (filtering out metadata nodes), else capabilities.
fn effective_caps(caps: &v4l2_capability) -> u32 {
    if caps.capabilities & V4L2_CAP_DEVICE_CAPS != 0 {
        caps.device_caps
    } else {
        caps.capabilities
    }
}

/// Why this node cannot be used for capture, or `None` when it can.
/// Single-planar streaming capture is what this backend implements;
/// multiplanar-only nodes and read()/write()-only nodes are rejected with
/// precise reasons.
fn unusable_reason(caps: &v4l2_capability) -> Option<&'static str> {
    let caps = effective_caps(caps);
    if caps & V4L2_CAP_VIDEO_CAPTURE == 0 {
        if caps & V4L2_CAP_VIDEO_CAPTURE_MPLANE != 0 {
            return Some("multiplanar-only capture is not supported");
        }
        return Some("not a video capture node");
    }
    if caps & V4L2_CAP_STREAMING == 0 {
        if caps & V4L2_CAP_READWRITE != 0 {
            return Some("read/write I/O only, no streaming");
        }
        return Some("no streaming I/O");
    }
    None
}

fn query_caps(file: &File) -> Result<v4l2_capability, String> {
    // SAFETY: zeroed is a valid bit pattern for this C struct; the ioctl
    // writes into it through the live fd.
    let mut caps: v4l2_capability = unsafe { std::mem::zeroed() };
    // SAFETY: caps is a valid v4l2_capability pointer for the live fd.
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), VIDIOC_QUERYCAP, &mut caps) };
    if ret < 0 {
        return Err(last_os_error("querying device capabilities"));
    }
    Ok(caps)
}

/// Enumerate the device's capture formats, pick the first supported one in
/// preference order, and set the stream geometry. `VIDIOC_S_FMT` returns
/// the actual geometry in the struct — the driver may adjust size, stride,
/// and even the pixel format, so everything is read back from it.
fn negotiate_format(file: &File) -> Result<NegotiatedFormat, String> {
    let fd = file.as_raw_fd();
    let mut supported = Vec::new();
    for index in 0..64u32 {
        // SAFETY: zeroed is a valid bit pattern for this C struct.
        let mut desc: v4l2_fmtdesc = unsafe { std::mem::zeroed() };
        desc.index = index;
        desc.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        // SAFETY: desc is a valid v4l2_fmtdesc pointer for the live fd.
        let ret = unsafe { libc::ioctl(fd, VIDIOC_ENUM_FMT, &mut desc) };
        if ret < 0 {
            break; // EINVAL ends the enumeration.
        }
        supported.push(desc.pixelformat);
    }
    let Some(&pixelformat) = FORMAT_PREFERENCE
        .iter()
        .find(|format| supported.contains(format))
    else {
        let offered = supported
            .iter()
            .map(|code| fourcc_string(*code))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "the camera offers no supported pixel format (offered: {offered})"
        ));
    };
    // SAFETY: zeroed is a valid bit pattern for these C structs.
    let mut pix: v4l2_pix_format = unsafe { std::mem::zeroed() };
    pix.width = REQUEST_WIDTH;
    pix.height = REQUEST_HEIGHT;
    pix.pixelformat = pixelformat;
    pix.field = V4L2_FIELD_ANY;
    // SAFETY: zeroed is a valid bit pattern for this C struct.
    let mut fmt: v4l2_format = unsafe { std::mem::zeroed() };
    fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    // Writing a union field is safe (only reads are unsafe): this
    // initializes exactly the bytes the ioctl reads for this buf type.
    fmt.fmt.pix = pix;
    // SAFETY: fmt is a valid v4l2_format pointer for the live fd.
    let ret = unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &mut fmt) };
    if ret < 0 {
        return Err(last_os_error("setting the camera format"));
    }
    // SAFETY: reading back the pix member written above; v4l2_pix_format
    // is Copy, so the union read is sound.
    let actual = unsafe { fmt.fmt.pix };
    if actual.width == 0 || actual.height == 0 {
        return Err("the camera returned an empty frame geometry".to_string());
    }
    Ok(NegotiatedFormat {
        pixelformat: actual.pixelformat,
        width: actual.width as usize,
        height: actual.height as usize,
        stride: actual.bytesperline as usize,
    })
}

/// Request mmap capture buffers, map them, and queue them all.
fn request_buffers(file: &File) -> Result<Vec<Mapping>, String> {
    let fd = file.as_raw_fd();
    // SAFETY: zeroed is a valid bit pattern for this C struct.
    let mut req: v4l2_requestbuffers = unsafe { std::mem::zeroed() };
    req.count = BUFFER_COUNT;
    req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    req.memory = V4L2_MEMORY_MMAP;
    // SAFETY: req is a valid v4l2_requestbuffers pointer for the live fd.
    let ret = unsafe { libc::ioctl(fd, VIDIOC_REQBUFS, &mut req) };
    if ret < 0 {
        return Err(last_os_error("requesting capture buffers"));
    }
    if req.count == 0 {
        return Err("the camera offered no capture buffers".to_string());
    }
    let mut mappings = Vec::with_capacity(req.count as usize);
    for index in 0..req.count {
        // SAFETY: zeroed is a valid bit pattern for this C struct.
        let mut buf: v4l2_buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.index = index;
        // SAFETY: buf is a valid v4l2_buffer pointer for the live fd.
        let ret = unsafe { libc::ioctl(fd, VIDIOC_QUERYBUF, &mut buf) };
        if ret < 0 {
            return Err(last_os_error("querying a capture buffer"));
        }
        let length = buf.length as usize;
        // SAFETY: reading the offset member of the m union, which QUERYBUF
        // filled for MMAP memory.
        let offset = unsafe { buf.m.offset } as libc::off_t;
        // SAFETY: mmap on the live fd with the driver-provided offset and
        // length; the result is checked for MAP_FAILED.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                offset,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(last_os_error("mapping a capture buffer"));
        }
        mappings.push(Mapping {
            ptr: ptr as *mut u8,
            len: length,
        });
        // SAFETY: buf is the queried buffer, valid to queue on the fd.
        let ret = unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut buf) };
        if ret < 0 {
            return Err(last_os_error("queueing a capture buffer"));
        }
    }
    Ok(mappings)
}

fn stream_on(file: &File) -> Result<(), String> {
    let mut type_: libc::c_int = V4L2_BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
    // SAFETY: type_ is a valid buf-type pointer for the live fd.
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), VIDIOC_STREAMON, &mut type_) };
    if ret < 0 {
        return Err(last_os_error("starting the camera stream"));
    }
    Ok(())
}

fn last_os_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}
