//! V4L2 constants and ioctl request codes over the pregenerated bindings
//! in [`super::v4l2_bindings`].
//!
//! The ioctl codes are computed with the asm-generic `_IOC` layout
//! (`dir<<30 | size<<16 | type<<8 | nr`), which x86_64 and aarch64 Linux
//! share; the fourcc constants use the kernel's `v4l2_fourcc` packing.
//! Every value is asserted against C-compiled truth in the tests below:
//! the expected numbers were printed by a C program (including
//! `<linux/videodev2.h>`) built and run in the same Linux container that
//! generated the bindings. If the kernel UAPI ever changes these layouts,
//! regenerate the bindings and update the expectations together.

use std::mem::size_of;

use super::v4l2_bindings::{
    v4l2_buffer, v4l2_capability, v4l2_fmtdesc, v4l2_format, v4l2_requestbuffers,
};

// --- _IOC layout (asm-generic/ioctl.h) ------------------------------------

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | (ty << 8) | nr) as libc::c_ulong
}

const fn ior<T>(ty: u32, nr: u32) -> libc::c_ulong {
    ioc(IOC_READ, ty, nr, size_of::<T>())
}

const fn iow<T>(ty: u32, nr: u32) -> libc::c_ulong {
    ioc(IOC_WRITE, ty, nr, size_of::<T>())
}

const fn iowr<T>(ty: u32, nr: u32) -> libc::c_ulong {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size_of::<T>())
}

/// `v4l2_fourcc(a, b, c, d)`: four characters packed little-endian.
const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

/// The v4l2 ioctl type byte (`'V'`, 0x56).
const V4L2_IOC_TYPE: u32 = b'V' as u32;

// --- ioctl request codes (numbers from linux/videodev2.h) ------------------

pub const VIDIOC_QUERYCAP: libc::c_ulong = ior::<v4l2_capability>(V4L2_IOC_TYPE, 0);
pub const VIDIOC_ENUM_FMT: libc::c_ulong = iowr::<v4l2_fmtdesc>(V4L2_IOC_TYPE, 2);
pub const VIDIOC_S_FMT: libc::c_ulong = iowr::<v4l2_format>(V4L2_IOC_TYPE, 5);
pub const VIDIOC_REQBUFS: libc::c_ulong = iowr::<v4l2_requestbuffers>(V4L2_IOC_TYPE, 8);
pub const VIDIOC_QUERYBUF: libc::c_ulong = iowr::<v4l2_buffer>(V4L2_IOC_TYPE, 9);
pub const VIDIOC_QBUF: libc::c_ulong = iowr::<v4l2_buffer>(V4L2_IOC_TYPE, 15);
pub const VIDIOC_DQBUF: libc::c_ulong = iowr::<v4l2_buffer>(V4L2_IOC_TYPE, 17);
pub const VIDIOC_STREAMON: libc::c_ulong = iow::<i32>(V4L2_IOC_TYPE, 18);
pub const VIDIOC_STREAMOFF: libc::c_ulong = iow::<i32>(V4L2_IOC_TYPE, 19);

// --- capability / type / memory / field constants --------------------------

pub const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
pub const V4L2_CAP_VIDEO_CAPTURE_MPLANE: u32 = 0x0000_1000;
pub const V4L2_CAP_READWRITE: u32 = 0x0100_0000;
pub const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
pub const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

pub const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
pub const V4L2_MEMORY_MMAP: u32 = 1;
pub const V4L2_FIELD_ANY: u32 = 0;

// --- pixel formats (v4l2_fourcc packing) -----------------------------------

pub const V4L2_PIX_FMT_GREY: u32 = fourcc(b'G', b'R', b'E', b'Y');
pub const V4L2_PIX_FMT_YUYV: u32 = fourcc(b'Y', b'U', b'Y', b'V');
pub const V4L2_PIX_FMT_UYVY: u32 = fourcc(b'U', b'Y', b'V', b'Y');
pub const V4L2_PIX_FMT_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
pub const V4L2_PIX_FMT_MJPEG: u32 = fourcc(b'M', b'J', b'P', b'G');
pub const V4L2_PIX_FMT_RGB24: u32 = fourcc(b'R', b'G', b'B', b'3');
pub const V4L2_PIX_FMT_BGR24: u32 = fourcc(b'B', b'G', b'R', b'3');

/// Render a fourcc as its four ASCII characters, for error messages.
pub fn fourcc_string(code: u32) -> String {
    String::from_utf8_lossy(&code.to_le_bytes()).into_owned()
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::super::v4l2_bindings::*;
    use super::*;

    /// Every expected value below was printed by a C program built against
    /// `<linux/videodev2.h>` in the same container that generated the
    /// bindings (x86_64, Debian bookworm linux-libc-dev).
    #[test]
    fn struct_sizes_match_the_kernel_uapi() {
        assert_eq!(size_of::<v4l2_capability>(), 104);
        assert_eq!(size_of::<v4l2_fmtdesc>(), 64);
        assert_eq!(size_of::<v4l2_format>(), 208);
        assert_eq!(size_of::<v4l2_pix_format>(), 48);
        assert_eq!(size_of::<v4l2_requestbuffers>(), 20);
        assert_eq!(size_of::<v4l2_buffer>(), 88);
        assert_eq!(size_of::<timeval>(), 16);
    }

    #[test]
    fn field_offsets_match_the_kernel_uapi() {
        assert_eq!(offset_of!(v4l2_format, fmt), 8);
        assert_eq!(offset_of!(v4l2_pix_format, width), 0);
        assert_eq!(offset_of!(v4l2_pix_format, bytesperline), 16);
        assert_eq!(offset_of!(v4l2_pix_format, sizeimage), 20);
        assert_eq!(offset_of!(v4l2_buffer, bytesused), 8);
        assert_eq!(offset_of!(v4l2_buffer, m), 64);
        assert_eq!(offset_of!(v4l2_buffer, length), 72);
        assert_eq!(offset_of!(v4l2_capability, capabilities), 84);
        assert_eq!(offset_of!(v4l2_capability, device_caps), 88);
        assert_eq!(offset_of!(v4l2_fmtdesc, pixelformat), 44);
        assert_eq!(offset_of!(v4l2_requestbuffers, memory), 8);
    }

    #[test]
    fn ioctl_codes_match_the_kernel_uapi() {
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
        assert_eq!(VIDIOC_ENUM_FMT, 0xc040_5602);
        assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605);
        assert_eq!(VIDIOC_REQBUFS, 0xc014_5608);
        assert_eq!(VIDIOC_QUERYBUF, 0xc058_5609);
        assert_eq!(VIDIOC_QBUF, 0xc058_560f);
        assert_eq!(VIDIOC_DQBUF, 0xc058_5611);
        assert_eq!(VIDIOC_STREAMON, 0x4004_5612);
        assert_eq!(VIDIOC_STREAMOFF, 0x4004_5613);
    }

    #[test]
    fn constants_match_the_kernel_uapi() {
        assert_eq!(V4L2_CAP_VIDEO_CAPTURE, 0x1);
        assert_eq!(V4L2_CAP_VIDEO_CAPTURE_MPLANE, 0x1000);
        assert_eq!(V4L2_CAP_STREAMING, 0x0400_0000);
        assert_eq!(V4L2_CAP_DEVICE_CAPS, 0x8000_0000);
        assert_eq!(V4L2_CAP_READWRITE, 0x0100_0000);
        assert_eq!(V4L2_BUF_TYPE_VIDEO_CAPTURE, 1);
        assert_eq!(V4L2_MEMORY_MMAP, 1);
        assert_eq!(V4L2_FIELD_ANY, 0);
        assert_eq!(V4L2_PIX_FMT_YUYV, 0x5659_5559);
        assert_eq!(V4L2_PIX_FMT_UYVY, 0x5956_5955);
        assert_eq!(V4L2_PIX_FMT_NV12, 0x3231_564e);
        assert_eq!(V4L2_PIX_FMT_GREY, 0x5945_5247);
        assert_eq!(V4L2_PIX_FMT_MJPEG, 0x4750_4a4d);
        assert_eq!(V4L2_PIX_FMT_RGB24, 0x3342_4752);
        assert_eq!(V4L2_PIX_FMT_BGR24, 0x3352_4742);
    }

    #[test]
    fn fourcc_string_renders_ascii() {
        assert_eq!(fourcc_string(V4L2_PIX_FMT_YUYV), "YUYV");
        assert_eq!(fourcc_string(V4L2_PIX_FMT_MJPEG), "MJPG");
    }
}
