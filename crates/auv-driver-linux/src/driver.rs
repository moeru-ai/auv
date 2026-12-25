use std::path::PathBuf;
use std::sync::{Arc, Mutex};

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
        capture_backend: self.capture_backend,
        restore_tokens: self.portal_state_root.clone().map(RestoreTokenStore::new),
        portal_app_id: self.portal_app_id.clone(),
        ..Default::default()
      })),
    })
  }
}

impl CaptureStreamCapability for LinuxDriverSession {
  /// Window capture streams are not supported on Linux.
  ///
  /// TODO(linux-window-source-target-binding): an XDG portal window source is
  /// chosen in the compositor's picker and its stream carries no window
  /// identity, so nothing proves it shows this AT-SPI window (GNOME), and
  /// xdg-desktop-portal-wlr offers a window source only with
  /// ext-image-copy-capture. Stream the window's display instead. Revisit when
  /// a source can be opened for a given window id (for example
  /// `ext-image-capture-source-v1` foreign toplevels, or a mutter window id
  /// that maps to the AT-SPI window) and an owner approves that binding.
  fn open_window_stream(&self, window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    let _ = (window, config, sink);
    Err(DriverError::unsupported_with_recovery(
      "window capture stream on Linux",
      "a portal window source cannot be bound to a window reference; stream its display",
    ))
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
