use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auv_driver_common::display::Display;
use auv_driver_common::window::Window;
use auv_driver_common::{
  CaptureStream, CaptureStreamCapability, Driver, DriverDescriptor, DriverError, DriverResult, DriverSession, EncodedSink, FrameSink,
  StreamConfig, VideoEncoder, VideoEncoderCapability, VideoEncoderConfig,
};

use crate::descriptor::{LinuxDriverDescriptor, linux_driver_descriptor};
use crate::native::portal::{ClipboardSession, RestoreTokenStore, ScreenCastSession};

/// Select the input mechanism explicitly; delivery failures never switch backends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputBackend {
  #[default]
  Portal,
  WaylandVirtual,
  Uinput,
}

/// Waits the Linux input backends insert around a click and after opening an
/// input device. Every backend runs the same click schedule (move, settle,
/// modifiers, press, hold, release); the defaults differ per backend, see
/// [`InputTiming::for_backend`].
///
/// These are application-model and device-discovery waits, not delivery
/// requirements: event-driven toolkits receive move, press and release in
/// order without them. Correctness bounds such as clipboard and paste quiet
/// windows are deliberately not part of this type.
///
/// TODO(input-timing-per-request): timing is fixed per driver. A per-action
/// override on `ClickOptions` needs an owner-approved proto/SDK slice; the
/// trigger is a caller (FlashCUA) that needs different timing per action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InputTiming {
  /// After the pointer moves, before the first modifier or button press.
  pub pointer_settle: Duration,
  /// Between a successful button press and its release.
  pub button_hold: Duration,
  /// After every modifier press and release of a modifier click.
  pub modifier_settle: Duration,
  /// After creating the uinput device, before its first event. Other backends
  /// ignore it: their sessions are ready when they open.
  pub device_ready: Duration,
}

impl InputTiming {
  /// No waits. Useful for event-driven targets and latency measurement.
  ///
  /// NOTICE: on uinput a zero `button_hold` may fall under libinput's ~25 ms
  /// button debounce, and a zero `device_ready` may send the first events
  /// before the compositor has discovered the device.
  pub const ZERO: Self = Self {
    pointer_settle: Duration::ZERO,
    button_hold: Duration::ZERO,
    modifier_settle: Duration::ZERO,
    device_ready: Duration::ZERO,
  };

  /// The timing each backend used before timing became configurable.
  pub const fn for_backend(backend: InputBackend) -> Self {
    match backend {
      InputBackend::Portal => Self {
        // NOTICE(portal-pointer-settle): games may update hover hit-testing only once
        // per rendered frame. Let an absolute EIS motion survive one 60 Hz frame
        // before pressing so the click is dispatched to the newly hovered control.
        pointer_settle: Duration::from_millis(20),
        // NOTICE(portal-game-click-pulse): some games sample mouse state once per
        // rendered frame. Hold the EIS button across two 60 Hz frames so a delivered
        // click is observable even when press begins just after a frame boundary.
        button_hold: Duration::from_millis(34),
        // NOTICE: no modifier settle, as before this backend shared the click plan.
        // The Mutter modifier-ordering delay of uinput was not reproduced on
        // EIS; add one here only with a live reproduction.
        modifier_settle: Duration::ZERO,
        device_ready: Duration::ZERO,
      },
      // Same pointer settle and button hold as the portal backend.
      // NOTICE: no modifier settle, as before this backend shared the click plan.
      // The Mutter modifier-ordering delay of uinput has not been reproduced on
      // wlroots virtual input; add one here only with a live reproduction.
      InputBackend::WaylandVirtual => Self {
        pointer_settle: Duration::from_millis(20),
        button_hold: Duration::from_millis(34),
        modifier_settle: Duration::ZERO,
        device_ready: Duration::ZERO,
      },
      InputBackend::Uinput => Self {
        pointer_settle: Duration::from_millis(20),
        // NOTICE: hold the button above libinput's ~25 ms button debounce so the
        // compositor does not drop a short press as a bounce.
        button_hold: Duration::from_millis(34),
        // NOTICE: Mutter can dispatch a pointer frame before pending keyboard
        // modifiers, even on one evdev device. Live GTK probes reproduced this.
        // Allow modifier propagation before the click or next pointer action;
        // remove when a compositor input-state acknowledgement is available.
        modifier_settle: Duration::from_millis(40),
        // NOTICE: uinput creation precedes udev/libinput discovery. There is no
        // compositor-neutral device-ready acknowledgement. Allow discovery before
        // the first event, as described in docs.kernel.org/input/uinput.html.
        // Remove this delay when a compositor acknowledgement is available.
        device_ready: Duration::from_millis(250),
      },
    }
  }
}

/// The timing of the default backend ([`InputBackend::Portal`]). A driver that
/// is not given a timing uses [`InputTiming::for_backend`] of its backend.
impl Default for InputTiming {
  fn default() -> Self {
    Self::for_backend(InputBackend::default())
  }
}

/// Select the screen capture mechanism explicitly; delivery failures never switch backends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureBackend {
  #[default]
  Portal,
  WaylandScreencopy,
}

#[derive(Clone, Debug, Default)]
pub struct LinuxDriver {
  input_backend: InputBackend,
  capture_backend: CaptureBackend,
  /// `None` keeps the selected backend's own defaults.
  input_timing: Option<InputTiming>,
  portal_state_root: Option<PathBuf>,
  #[cfg(target_os = "linux")]
  portal_app_id: Option<ashpd::AppID>,
  #[cfg(not(target_os = "linux"))]
  portal_app_id: Option<String>,
}

impl LinuxDriver {
  pub fn new() -> Self {
    Self::default()
  }

  /// Selects the foreground input mechanism for newly opened sessions.
  pub fn with_input_backend(mut self, backend: InputBackend) -> Self {
    self.input_backend = backend;
    self
  }

  /// Replaces the input waits of newly opened sessions. Without this call a
  /// session uses [`InputTiming::for_backend`] of its input backend, whatever
  /// order the builder methods run in.
  pub fn with_input_timing(mut self, timing: InputTiming) -> Self {
    self.input_timing = Some(timing);
    self
  }

  /// Selects the screen capture mechanism for newly opened sessions.
  pub fn with_capture_backend(mut self, backend: CaptureBackend) -> Self {
    self.capture_backend = backend;
    self
  }

  /// Persists opaque portal restore tokens below a daemon-owned state root.
  pub fn with_portal_state_root(mut self, root: PathBuf) -> Self {
    self.portal_state_root = Some(root);
    self
  }

  /// Associates every Portal D-Bus connection with the caller's desktop ID.
  /// The caller must install a matching desktop entry before opening a Portal.
  pub fn with_portal_app_id(mut self, app_id: String) -> auv_driver_common::DriverResult<Self> {
    #[cfg(target_os = "linux")]
    let app_id = app_id.parse::<ashpd::AppID>().map_err(|error| crate::error::invalid_input(error.to_string()))?;
    self.portal_app_id = Some(app_id);
    Ok(self)
  }

  pub fn linux_descriptor(&self) -> LinuxDriverDescriptor {
    linux_driver_descriptor()
  }
}

#[derive(Clone, Debug)]
pub struct LinuxDriverSession {
  pub(crate) state: Arc<Mutex<LinuxDriverSessionState>>,
}

#[derive(Debug, Default)]
pub(crate) struct LinuxDriverSessionState {
  // TODO(linux-portal-remote-desktop-shared-session): input and clipboard use
  // separate RemoteDesktop sessions, so live validation still requests those
  // permissions separately. Merge only after an owner-approved slice defines
  // combined RequestClipboard/SelectDevices/Start and clipboard transfer
  // thread ownership.
  // TODO(linux-portal-clipboard-restore): persistent clipboard authorization
  // is deferred with that shared-session slice because GNOME currently hangs
  // when the standalone clipboard session calls SelectDevices with no devices.
  pub(crate) clipboard_session: Option<ClipboardSession>,
  pub(crate) input_session: Option<Arc<Mutex<crate::input::InputSession>>>,
  pub(crate) input_backend: InputBackend,
  pub(crate) input_timing: InputTiming,
  pub(crate) capture_backend: CaptureBackend,
  pub(crate) screencast_session: Option<ScreenCastSession>,
  pub(crate) restore_tokens: Option<RestoreTokenStore>,
  #[cfg(target_os = "linux")]
  pub(crate) portal_app_id: Option<ashpd::AppID>,
  #[cfg(not(target_os = "linux"))]
  pub(crate) portal_app_id: Option<String>,
}

impl LinuxDriverSession {
  pub fn linux_descriptor(&self) -> LinuxDriverDescriptor {
    linux_driver_descriptor()
  }
}

impl Driver for LinuxDriver {
  type Session = LinuxDriverSession;

  fn descriptor(&self) -> DriverDescriptor {
    self.linux_descriptor().as_driver_descriptor()
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    Ok(LinuxDriverSession {
      state: Arc::new(Mutex::new(LinuxDriverSessionState {
        input_backend: self.input_backend,
        input_timing: self.input_timing.unwrap_or(InputTiming::for_backend(self.input_backend)),
        capture_backend: self.capture_backend,
        restore_tokens: self.portal_state_root.clone().map(RestoreTokenStore::new),
        portal_app_id: self.portal_app_id.clone(),
        ..Default::default()
      })),
    })
  }
}

impl CaptureStreamCapability for LinuxDriverSession {
  /// Streams `window`'s own content where the compositor can name its
  /// toplevel without a picker: on Sway 1.12 or newer, the Sway view of the
  /// window's process and title is captured over `ext-image-copy-capture-v1`
  /// (`linux.ext-image-copy-capture.stream.shm` in each frame's `backend`).
  /// GNOME, KDE and other compositors return `Unsupported` with the reason;
  /// stream the window's display there.
  ///
  /// NOTICE: window streams never use the portal, so `CaptureBackend`
  /// (which selects the display capture mechanism) does not apply to them.
  fn open_window_stream(&self, window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    #[cfg(target_os = "linux")]
    {
      crate::capture::open_window_stream(window, config, sink)
    }
    #[cfg(not(target_os = "linux"))]
    {
      let _ = (window, config, sink);
      Err(DriverError::unsupported("window capture stream outside Linux"))
    }
  }

  /// Streams the portal ScreenCast monitor that contains `display`, as
  /// DMA-BUF frames imported through EGL when the host can import them
  /// (`linux.pipewire.stream.dmabuf` in each frame's `backend`), else over
  /// SHM (`linux.pipewire.stream.shm`).
  fn open_display_stream(&self, display: &Display, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    if self.state.lock().expect("linux driver session state poisoned").capture_backend == CaptureBackend::WaylandScreencopy {
      // TODO(linux-wlr-resident-stream): wlr-screencopy is one-shot here. A
      // resident stream on that backend needs a per-frame screencopy (or
      // ext-image-copy-capture) loop; the portal stream must not silently
      // replace an explicitly selected capture backend.
      return Err(DriverError::unsupported_with_recovery(
        "display capture stream on the wlr-screencopy capture backend",
        "select the portal capture backend to stream a display",
      ));
    }
    crate::capture::open_display_stream(&self.state, display, config, sink)
  }
}

impl VideoEncoderCapability for LinuxDriverSession {
  /// Opens an H.264 encoder for this session's display stream frames: NVENC
  /// when the host has an NVIDIA GPU and driver, else Cisco's openh264 in
  /// software (`hardware: false`, NVENC's error as the fallback reason).
  /// Hosts with neither get `Unsupported` naming both.
  ///
  /// NOTICE(nvenc-sys-subset): the NVENC struct layouts were checked against
  /// the header on x86_64 and aarch64 only, and openh264's layouts on the
  /// same two, so other architectures report `Unsupported`.
  /// TODO(linux-vaapi-encoder): VA-API would give Intel and AMD GPUs a
  /// hardware encoder before the software fallback; add it when such a host
  /// needs stream video at a frame rate openh264 cannot hold.
  fn open_video_encoder(&self, config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<Box<dyn VideoEncoder>> {
    #[cfg(all(
      target_os = "linux",
      any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
      let nvenc =
        crate::native::nvenc::NvencEncoder::open(config, Arc::clone(&sink)).map(|encoder| Box::new(encoder) as Box<dyn VideoEncoder>);
      crate::native::openh264::fall_back(nvenc, config, sink)
    }
    #[cfg(not(all(
      target_os = "linux",
      any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    {
      let _ = (config, sink);
      Err(DriverError::unsupported("H.264 stream encoding outside x86_64 and aarch64 Linux"))
    }
  }
}

impl DriverSession for LinuxDriverSession {
  fn descriptor(&self) -> DriverDescriptor {
    self.linux_descriptor().as_driver_descriptor()
  }
}

#[cfg(test)]
#[path = "driver_test.rs"]
mod tests;
