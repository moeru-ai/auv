//! Platform-neutral parts of [`crate::wgc::FrameStream`]: the clock its frames are stamped on and
//! the rule for recycling the textures frames are copied into. They live outside the
//! Windows-only stream module so their invariants are unit tested on every OS.

// Off Windows only the tests use this module.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

/// Converts a QueryPerformanceCounter reading at `frequency` ticks per second into nanoseconds,
/// without overflowing for counters far beyond a year of uptime. A frequency that is not positive
/// yields 0.
pub(crate) fn qpc_to_ns(counter: i64, frequency: i64) -> i64 {
  if frequency <= 0 {
    return 0;
  }
  (i128::from(counter) * 1_000_000_000 / i128::from(frequency)) as i64
}

/// Converts a WGC `Direct3D11CaptureFrame::SystemRelativeTime` into nanoseconds on the
/// [`qpc_to_ns`] clock.
///
/// NOTICE: `SystemRelativeTime` is the QueryPerformanceCounter expressed in 100 ns units
/// (`counter * 10^7 / frequency`), not raw QPC ticks, so it scales by 100 and must not be divided
/// by `QueryPerformanceFrequency` (which is only right when the frequency is 10 MHz). See
/// `DarthAffe/ScreenCapture.NET/ScreenCapture.NET.WGC/WGCScreenCapture.cs:324-326` and
/// `LizardByte/Sunshine/src/platform/windows/display_wgc.cpp:232`.
pub(crate) fn system_relative_time_ns(hundred_ns: i64) -> i64 {
  hundred_ns.saturating_mul(100)
}

/// Idle textures of one stream, all of one size, kept for reuse when a frame copied into one of
/// them is dropped.
///
/// The size and the idle list sit behind one lock (the caller's) so a texture returned at an old
/// size cannot be admitted after a resize cleared the list. Generic over the texture type so the
/// rule is testable without a D3D11 device.
pub(crate) struct IdleTextures<T> {
  size: (u32, u32),
  idle: Vec<T>,
  limit: usize,
}

impl<T> IdleTextures<T> {
  /// An empty set that keeps at most `limit` idle textures.
  pub(crate) fn new(limit: usize) -> Self {
    Self {
      size: (0, 0),
      idle: Vec::new(),
      limit,
    }
  }

  /// An idle texture of `size`, if one is kept. A new size retires every idle texture; frames
  /// still out at the old size are released when they come back.
  pub(crate) fn take(&mut self, size: (u32, u32)) -> Option<T> {
    if self.size != size {
      self.size = size;
      self.idle.clear();
    }
    self.idle.pop()
  }

  /// Keeps `texture` for reuse when it still has the current size and there is room. Returns
  /// whether it was kept; a texture that is not kept is dropped by the caller.
  pub(crate) fn give_back(&mut self, size: (u32, u32), texture: T) -> bool {
    if size != self.size || self.idle.len() >= self.limit {
      return false;
    }
    self.idle.push(texture);
    true
  }
}

#[cfg(test)]
#[path = "wgc_stream_policy_test.rs"]
mod tests;
