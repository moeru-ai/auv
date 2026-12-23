//! Platform-neutral parts of [`crate::wgc::FrameStream`]: the clock its frames are stamped on,
//! the rule for recycling the textures frames are copied into, the session settings a stream asks
//! for, how a resident stream follows a size change, and the wake signal it raises for its owner.
//! They live outside the Windows-only stream module so their invariants are unit tested on every
//! OS.

// Off Windows only the tests use this module.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use std::sync::{Condvar, Mutex};
use std::time::Duration;

use auv_driver_common::geometry::Insets;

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

/// How a WGC capture session is configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionSettings {
  /// The yellow capture border around the target.
  pub(crate) border_required: bool,
  /// Whether the cursor is drawn into frames.
  pub(crate) cursor_capture: bool,
  /// `GraphicsCaptureSession.MinUpdateInterval` in 100 ns units; `None` keeps the OS default
  /// (about 60 updates per second).
  pub(crate) min_update_interval_hns: Option<i64>,
  /// `GraphicsCaptureSession.IncludeSecondaryWindows`: menus, popups and dialogs owned by the
  /// window are composed into its frames.
  pub(crate) include_secondary_windows: bool,
}

impl SessionSettings {
  /// Background sessions and on-demand captures: no border and no cursor, every other setting at
  /// the OS default, as before resident streams existed.
  pub(crate) fn on_demand() -> Self {
    Self {
      border_required: false,
      cursor_capture: false,
      min_update_interval_hns: None,
      include_secondary_windows: false,
    }
  }

  /// A resident window stream capped at `max_fps`: no border and no cursor (the overlay owns the
  /// cursor presentation), the update interval from [`min_update_interval_hns`], and the
  /// window's own menus and popups, which are what a UI-automation consumer needs to see.
  pub(crate) fn resident(max_fps: u32) -> Self {
    Self {
      min_update_interval_hns: Some(min_update_interval_hns(max_fps)),
      include_secondary_windows: true,
      ..Self::on_demand()
    }
  }
}

/// The `MinUpdateInterval` for a stream capped at `max_fps` (0 counts as 1), in 100 ns units:
/// half the frame interval, and at least 1 ms.
///
/// NOTICE: `MinUpdateInterval` is an OS throttle, not a cadence. Left at the default, WGC caps at
/// about 60 updates per second; values below 1 ms fall back to that cap
/// (`DarthAffe/ScreenCapture.NET/ScreenCapture.NET.WGC/WGCScreenCapture.cs:50-51`, citing
/// `robmikh/Win32CaptureSample#82`). Half the frame interval follows OBS
/// (`libobs-winrt/winrt-capture.cpp:35-44`): WGC may then update up to twice per frame interval,
/// so a change is never held back a whole interval, and the stream paces delivery itself
/// (`crate::capture_stream::FramePacer`).
pub(crate) fn min_update_interval_hns(max_fps: u32) -> i64 {
  let frame_interval_hns = 10_000_000 / i64::from(max_fps.max(1));
  (frame_interval_hns / 2).max(10_000)
}

/// How a frame of a stream that follows resizes in place relates to its frame pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameFit {
  /// The frame has the pool's size.
  Fits,
  /// The frame's surface still has the size of the pool before the last `Recreate`: it was
  /// rendered before the pool got the new size. It is dropped.
  Stale,
  /// The capture item's content size differs from the pool's: the window was resized.
  Resized,
}

/// Classifies a frame by the pool size, the frame's `ContentSize` and its surface size.
///
/// NOTICE: after `Direct3D11CaptureFramePool::Recreate`, frames rendered before the recreate still
/// arrive with the old surface size; ScreenCapture.NET drops them ("a frame from right before the
/// pool got the new size", `ScreenCapture.NET.WGC/WGCScreenCapture.cs:222-301`), as does
/// windows-capture for the frame that triggered the recreate
/// (`NiiightmareXD/windows-capture/src/graphics_capture_api.rs:242-245`). A zero content size is
/// not a resize: the frame is kept, as the reopen-only path always did.
pub(crate) fn frame_fit(pool: (u32, u32), content: (i32, i32), surface: (u32, u32)) -> FrameFit {
  if surface != pool {
    return FrameFit::Stale;
  }
  let (width, height) = content;
  if width > 0 && height > 0 && (width as u32, height as u32) != pool {
    return FrameFit::Resized;
  }
  FrameFit::Fits
}

/// What a stream that follows resizes in place does when the content size changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizeAction {
  /// Drop the frame and keep the pool: the new size is not the window's.
  Ignore,
  /// `Direct3D11CaptureFramePool::Recreate` at the new size: same session, frames keep flowing.
  Recreate,
  /// End this OS stream; its owner opens a new one on the same window.
  Reopen,
}

/// Decides how to follow a content size change of the window behind a resident stream, from
/// whether the window is minimized and its invisible border (`crate::window::invisible_border`)
/// when the stream opened and now.
///
/// NOTICE: a minimized window reports a title-bar-sized content (for example 160x28, also right
/// after a restore); ScreenCapture.NET only treats a size change as a resize while the window is
/// not minimized (`ScreenCapture.NET.WGC/WGCScreenCapture.cs:222-301`). Recreating at that size
/// would shrink the stream to the title bar until the next real resize.
///
/// NOTICE: a recreated pool keeps the content origin the session opened with. Measured on
/// Windows 11 (`background-session-eval geometry`,
/// `docs/ai/references/driver/2026-10-10-windows-background-session.md`): a window whose DWM frame
/// bounds first covered its whole rectangle and, after a move, only its visible frame kept
/// arriving from the old origin after `Recreate`, offset by the invisible border. So `Recreate`
/// is only taken while the border is the one the session opened with; when it changed, or cannot
/// be read, the stream reopens. Removal condition: `Recreate` keeping frames aligned with the
/// window's current frame bounds on the supported Windows builds.
///
/// TODO(windows-stream-live-size): ScreenCapture.NET also requires the new content size to match
/// the window's live size. Not done until a live resize run shows WGC content size and the DWM
/// frame size agree exactly; a systematic one-pixel disagreement would freeze the stream.
pub(crate) fn resize_action(minimized: bool, opened: Option<Insets>, now: Option<Insets>) -> ResizeAction {
  if minimized {
    return ResizeAction::Ignore;
  }
  match (opened, now) {
    (Some(opened), Some(now)) if opened == now => ResizeAction::Recreate,
    _ => ResizeAction::Reopen,
  }
}

/// Wakes the owner of a resident stream: a frame arrived, or the stream closed, failed, needs a
/// reopen or is being stopped. A notification before the owner waits is kept, so none is lost.
#[derive(Debug, Default)]
pub(crate) struct Wake {
  pending: Mutex<bool>,
  condvar: Condvar,
}

impl Wake {
  pub(crate) fn notify(&self) {
    *self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
    self.condvar.notify_all();
  }

  /// Waits until notified or `timeout` passes, and clears the notification. Returns whether it
  /// was notified.
  pub(crate) fn wait(&self, timeout: Duration) -> bool {
    let pending = self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut pending, _) =
      self.condvar.wait_timeout_while(pending, timeout, |pending| !*pending).unwrap_or_else(|poisoned| poisoned.into_inner());
    std::mem::take(&mut *pending)
  }
}

#[cfg(test)]
#[path = "wgc_stream_policy_test.rs"]
mod tests;
