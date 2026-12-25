//! One client-allocated `wl_shm` buffer that a compositor copies a capture
//! into (wlr-screencopy one-shot captures, ext-image-copy-capture streams).
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use auv_driver_common::error::DriverResult;
use wayland_client::protocol::{
  wl_buffer::WlBuffer,
  wl_shm::{self, WlShm},
  wl_shm_pool::WlShmPool,
};
use wayland_client::{Dispatch, QueueHandle};

use crate::error::backend;

/// A memfd-backed `wl_shm` buffer mapped into this process. Dropping it
/// destroys the buffer and its pool and unmaps the memory.
pub(crate) struct ShmBuffer {
  _fd: OwnedFd,
  pool: WlShmPool,
  buffer: WlBuffer,
  map: *mut u8,
  length: usize,
  format: wl_shm::Format,
  width: u32,
  height: u32,
  stride: u32,
}

impl ShmBuffer {
  pub(crate) fn allocate<D>(
    shm: &WlShm,
    format: wl_shm::Format,
    width: u32,
    height: u32,
    stride: u32,
    qh: &QueueHandle<D>,
  ) -> DriverResult<Self>
  where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
  {
    if width == 0 || height == 0 || stride == 0 {
      return Err(backend("the compositor asked for an shm buffer with invalid dimensions"));
    }
    if u64::from(stride) < u64::from(width) * 4 {
      return Err(backend(format!("shm buffer stride {stride} is narrower than row width {}", u64::from(width) * 4)));
    }
    let length = usize::try_from(u64::from(stride) * u64::from(height)).map_err(|_| backend("shm buffer size overflows"))?;
    // SAFETY: `name` is a valid NUL-terminated C string with standard CLOEXEC flags.
    let raw_fd = unsafe { libc::memfd_create(c"auv-wayland-shm".as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
      return Err(backend(format!("create shm buffer memfd: {}", std::io::Error::last_os_error())));
    }
    // SAFETY: `raw_fd` is a freshly created fd uniquely owned by this scope.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    // SAFETY: `fd` is valid and `length` is positive.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) } < 0 {
      return Err(backend(format!("resize shm buffer memfd: {}", std::io::Error::last_os_error())));
    }
    let pool_len = i32::try_from(length).map_err(|_| backend("shm buffer exceeds the i32 pool size"))?;
    let pool = shm.create_pool(fd.as_fd(), pool_len, qh, ());
    let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, format, qh, ());
    // SAFETY: mapping covers the exact resized exclusive memfd and is unmapped in Drop.
    let map = unsafe { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
    if map == libc::MAP_FAILED {
      buffer.destroy();
      pool.destroy();
      return Err(backend(format!("mmap shm buffer memfd: {}", std::io::Error::last_os_error())));
    }
    Ok(Self {
      _fd: fd,
      pool,
      buffer,
      map: map.cast(),
      length,
      format,
      width,
      height,
      stride,
    })
  }

  pub(crate) fn wl_buffer(&self) -> &WlBuffer {
    &self.buffer
  }

  pub(crate) fn format(&self) -> wl_shm::Format {
    self.format
  }

  pub(crate) fn width(&self) -> u32 {
    self.width
  }

  pub(crate) fn height(&self) -> u32 {
    self.height
  }

  pub(crate) fn stride(&self) -> u32 {
    self.stride
  }

  /// The mapped bytes. Read them only after the compositor reported the copy
  /// done (`ready`) and before the buffer is attached to the next capture.
  pub(crate) fn bytes(&self) -> &[u8] {
    // SAFETY: the mapping lifetime is bound to `self`; callers read only
    // between a finished copy and the next one.
    unsafe { std::slice::from_raw_parts(self.map, self.length) }
  }
}

impl Drop for ShmBuffer {
  fn drop(&mut self) {
    // Dropping wayland-client proxies does not send destroy; destroy the buffer before the pool.
    self.buffer.destroy();
    self.pool.destroy();
    // SAFETY: `self.map` was mapped by `allocate` with fixed length `self.length`.
    unsafe {
      libc::munmap(self.map.cast(), self.length);
    }
  }
}
