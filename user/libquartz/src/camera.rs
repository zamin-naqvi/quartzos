//! Cameras (USB video class), ABI v3.
//!
//! ```ignore
//! camera::start(1280, 720)?;
//! let mut buf = Vec::new();
//! if let Some(f) = camera::frame(&mut buf, last_seq)? { /* decode buf */ }
//! ```
//! Frames are JPEG (`CAM_FMT_MJPEG`) or packed YUY2 (`CAM_FMT_YUY2`). The
//! stream stops by itself 3 s after the last `frame` call.

use alloc::string::String;
use alloc::vec::Vec;

pub use quartz_abi::{CameraInfo, FrameInfo, CAM_FMT_MJPEG, CAM_FMT_YUY2};

use crate::sys::{self, nr, Error, Result};

fn cstr(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

pub fn info() -> CameraInfo {
    let mut i = CameraInfo::default();
    unsafe { sys::syscall1(nr::CAMERA_INFO, &mut i as *mut _ as u64) };
    i
}

pub fn present() -> bool {
    info().flags & 1 != 0
}

pub fn name() -> String {
    cstr(&info().name)
}

/// Last error reported by the driver, if any.
pub fn error() -> Option<String> {
    let e = cstr(&info().error);
    (!e.is_empty()).then_some(e)
}

pub fn start(w: u32, h: u32) -> Result<()> {
    sys::check(unsafe { sys::syscall2(nr::CAMERA_START, w as u64, h as u64) }).map(|_| ())
}

pub fn stop() {
    unsafe { sys::syscall0(nr::CAMERA_STOP) };
}

/// The newest frame if it isn't `after_seq` (resizes `buf` as needed).
pub fn frame(buf: &mut Vec<u8>, after_seq: u64) -> Result<Option<FrameInfo>> {
    loop {
        let mut fi = FrameInfo::default();
        if buf.len() < 64 * 1024 {
            buf.resize(64 * 1024, 0);
        }
        let r = unsafe { sys::syscall4(nr::CAMERA_FRAME, buf.as_mut_ptr() as u64, buf.len() as u64, &mut fi as *mut _ as u64, after_seq) };
        match sys::check(r) {
            Ok(n) => {
                fi.len = n as u32;
                return Ok(Some(fi));
            }
            Err(Error::WouldBlock) => return Ok(None),
            Err(Error::BufferTooSmall) => buf.resize(fi.len as usize + 4096, 0),
            Err(e) => return Err(e),
        }
    }
}
