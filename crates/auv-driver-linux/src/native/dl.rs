//! Run-time loading of system libraries that AUV must not link at build time
//! (libgbm here, while libEGL loads through `khronos-egl`'s `dynamic`
//! loader; the NVIDIA driver libraries for NVENC; Cisco's libopenh264).
//!
//! A host without the library builds and runs AUV; only the feature that
//! needs it reports itself unavailable.

use auv_driver_common::error::DriverResult;
use libloading::Library;

use crate::error::backend;

/// Resolves `name` in `library` as a function pointer.
///
/// # Safety
/// `T` must be the function pointer type the library's header declares for
/// `name`, and the pointer must not be called after `library` is dropped.
pub(crate) unsafe fn symbol<T: Copy>(library: &Library, name: &str) -> DriverResult<T> {
  // SAFETY: forwarded to the caller.
  unsafe { library.get::<T>(name.as_bytes()) }.map(|symbol| *symbol).map_err(|error| backend(format!("{name} is missing: {error}")))
}
