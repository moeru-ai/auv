//! DMA-BUF frames on the GPU: EGL import, a GPU copy into an owned RGBA8
//! texture, and RGBA read-back on request.
//!
//! libEGL (and libgbm for the GBM platform) are loaded at run time, so the
//! driver builds and runs without them; a missing loader only disables
//! DMA-BUF and capture streams negotiate SHM. The GL context is surfaceless
//! and current on the PipeWire worker thread that owns the stream: every
//! call here must run on that thread ([`GpuCopier`] is neither `Send` nor
//! `Sync`).
//!
//! Import path: `eglCreateImageKHR(EGL_LINUX_DMA_BUF_EXT)` -> texture ->
//! framebuffer blit into an RGBA8 texture (2026-10-22 Linux capture stream
//! probe, branch `agent/linux-capture-stream-probe`). `glCopyImageSubData`
//! is not used: an XR24 import is not in RGBA8's copy-compatibility class
//! (`GL_INVALID_OPERATION` on NVIDIA 610.57).

use std::collections::HashMap;
use std::ffi::{CString, c_int, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::rc::Rc;

use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::PixelSize;
use drm_fourcc::DrmModifier;
use glow::HasContext;
use khronos_egl as egl;
use libloading::Library;

use super::frame_layout::PixelRect;
use crate::error::backend;
use crate::native::dl::symbol;

/// libEGL loaded at run time with its EGL 1.5 entry points.
///
/// NOTICE(linux-egl-crate-errors): `khronos-egl` reads `eglGetError` after a
/// failed call and unwraps it, so a driver that fails a call but reports
/// `EGL_SUCCESS` or a vendor error code panics inside the crate instead of
/// returning an error. Every Khronos-conformant driver sets a listed code;
/// the crate's `src/lib.rs` (`get_error().unwrap()`) is the place to fix it.
type Egl = egl::DynamicInstance<egl::EGL1_5>;

// NOTICE(linux-egl-extension-constants): `khronos-egl` carries core EGL only.
// These tokens come from `eglext.h` (`EGL_KHR_platform_gbm`,
// `EGL_EXT_platform_device`, `EGL_EXT_image_dma_buf_import` and
// `EGL_EXT_image_dma_buf_import_modifiers`), so they stay local.
const EGL_PLATFORM_GBM_KHR: egl::Enum = 0x31D7;
const EGL_PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;
const EGL_LINUX_DMA_BUF_EXT: egl::Enum = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: egl::Int = 0x3271;

/// Per-plane `(fd, offset, pitch, modifier lo, modifier hi)` attributes of
/// `EGL_EXT_image_dma_buf_import` and `EGL_EXT_image_dma_buf_import_modifiers`.
const PLANE_ATTRIBUTES: [[egl::Int; 5]; 4] = [
  [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
  [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
  [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
  [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

/// `eglQueryDmaBufModifiersEXT` (`EGL_EXT_image_dma_buf_import_modifiers`).
type QueryDmaBufModifiers =
  unsafe extern "C" fn(egl::EGLDisplay, egl::Int, egl::Int, *mut u64, *mut egl::Boolean, *mut egl::Int) -> egl::Boolean;
/// `eglQueryDevicesEXT` (`EGL_EXT_device_enumeration`).
type QueryDevices = unsafe extern "C" fn(egl::Int, *mut *mut c_void, *mut egl::Int) -> egl::Boolean;
/// `glEGLImageTargetTexture2DOES` (`GL_OES_EGL_image`).
type ImageTargetTexture2D = unsafe extern "C" fn(u32, *mut c_void);

/// GL entry points glow calls here, including those it calls while it loads
/// (`glGetString`, `glGetIntegerv`, `glGetStringi`).
///
/// NOTICE(linux-egl-gl-preflight): glow panics when it calls an entry point
/// that did not load. Each one is resolved first, so a driver without one
/// disables DMA-BUF with an error rather than panicking on the PipeWire
/// worker.
const GL_FUNCTIONS: [&str; 17] = [
  "glGetString",
  "glGetStringi",
  "glGetIntegerv",
  "glGenTextures",
  "glDeleteTextures",
  "glBindTexture",
  "glTexStorage2D",
  "glGenFramebuffers",
  "glDeleteFramebuffers",
  "glBindFramebuffer",
  "glFramebufferTexture2D",
  "glCheckFramebufferStatus",
  "glBlitFramebuffer",
  "glReadPixels",
  "glPixelStorei",
  "glFinish",
  "glGetError",
];

/// One DMA-BUF plane as PipeWire hands it out.
#[derive(Clone, Copy, Debug)]
pub(super) struct DmabufPlane {
  pub(super) fd: i64,
  pub(super) offset: u32,
  pub(super) stride: u32,
}

/// What one DMA-BUF buffer holds. An import is cached per buffer and redone
/// when this changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DmabufLayout {
  pub(super) width: u32,
  pub(super) height: u32,
  pub(super) fourcc: u32,
  pub(super) modifier: u64,
}

/// A GBM device on a render node, for the GBM EGL platform.
///
/// Field order is drop order: the device is destroyed in `Drop`, then the
/// render node fd closes, then libgbm unloads.
///
/// NOTICE(linux-gbm-dlopen): libgbm stays a small `dlopen` of two symbols.
/// The `gbm` crate links libgbm at build time (`gbm-sys`) and its default
/// features pull in wayland-server, which would break the run-time loading
/// the module doc requires. Revisit if `gbm` gains a run-time loader.
struct GbmDevice {
  device: *mut c_void,
  destroy: unsafe extern "C" fn(*mut c_void),
  _fd: OwnedFd,
  _library: Library,
  node: String,
}

impl GbmDevice {
  /// Opens libgbm and a device on `AUV_EGL_RENDER_NODE` or the first render
  /// node.
  ///
  /// NOTICE(linux-egl-render-node): `AUV_EGL_RENDER_NODE` (for example
  /// `/dev/dri/renderD129`) picks the GPU on hosts with several; the first
  /// render node is the default.
  fn open() -> DriverResult<Self> {
    let node = match std::env::var("AUV_EGL_RENDER_NODE") {
      Ok(node) if !node.is_empty() => node,
      _ => first_render_node().ok_or_else(|| backend("no /dev/dri render node"))?,
    };
    // SAFETY: loading the system GBM loader runs its constructors only.
    let library = unsafe { Library::new("libgbm.so.1") }.map_err(|error| backend(format!("libgbm.so.1 could not be loaded: {error}")))?;
    // SAFETY: signatures from `gbm.h`; `library` outlives them in `Self`.
    let (create, destroy) = unsafe {
      (
        symbol::<unsafe extern "C" fn(c_int) -> *mut c_void>(&library, "gbm_create_device")?,
        symbol::<unsafe extern "C" fn(*mut c_void)>(&library, "gbm_device_destroy")?,
      )
    };
    let node_c = CString::new(node.clone()).map_err(|error| backend(error.to_string()))?;
    // SAFETY: open(2) of a device path.
    let raw = unsafe { libc::open(node_c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if raw < 0 {
      return Err(backend(format!("{node} could not be opened: {}", std::io::Error::last_os_error())));
    }
    // SAFETY: `raw` is an fd this function just opened and owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `raw` is an open render node that outlives the device.
    let device = unsafe { create(raw) };
    if device.is_null() {
      return Err(backend(format!("gbm_create_device({node}) failed")));
    }
    Ok(Self {
      device,
      destroy,
      _fd: fd,
      _library: library,
      node,
    })
  }
}

impl Drop for GbmDevice {
  fn drop(&mut self) {
    // SAFETY: created in `open`, destroyed once, after every EGL display on it.
    unsafe { (self.destroy)(self.device) };
  }
}

/// An initialized EGL display. A GBM-platform display is terminated on drop,
/// before the GBM device it sits on (a field, so it drops after
/// `Drop::drop`). A device-platform display is never terminated.
///
/// NOTICE(linux-egl-shared-display): EGL returns the same `EGLDisplay` for
/// the same platform and native display in one process, and `eglTerminate`
/// is not reference counted. Each node opens its own `gbm_device`, so GBM
/// displays are per node and safe to terminate. The device platform has one
/// display per EGL device for the whole process: terminating it when one
/// node stops would break every other node's imports (`EGL_NOT_INITIALIZED`),
/// and three such failures reject the modifier for the process. That display
/// stays initialized, and libEGL stays loaded, until the process exits:
/// `khronos-egl` opens libEGL with `RTLD_NODELETE` on Linux
/// (`load_required_from_filename`, khronos-egl issue #14), so dropping the
/// last instance never unloads the driver behind that display.
struct Display {
  raw: egl::Display,
  egl: Rc<Egl>,
  /// Only a GBM-platform display is terminated; see above.
  terminate: bool,
  _gbm: Option<GbmDevice>,
}

impl Drop for Display {
  fn drop(&mut self) {
    if self.terminate {
      // Initialized in `GpuCopier::open` on this node's own GBM device,
      // terminated once.
      let _ = self.egl.terminate(self.raw);
    }
  }
}

/// A GL context current on the worker thread; released and destroyed on drop.
struct Context {
  raw: egl::Context,
  display: egl::Display,
  egl: Rc<Egl>,
}

impl Drop for Context {
  fn drop(&mut self) {
    // The context belongs to `display`, which is still initialized (it drops
    // after this guard), and is destroyed once.
    let _ = self.egl.make_current(self.display, None, None, None);
    let _ = self.egl.destroy_context(self.display, self.raw);
  }
}

struct ImportedBuffer {
  image: egl::Image,
  texture: glow::Texture,
  framebuffer: glow::Framebuffer,
  layout: DmabufLayout,
}

/// An owned RGBA8 texture holding one frame, with a framebuffer to read it.
struct OwnedTexture {
  texture: glow::Texture,
  framebuffer: glow::Framebuffer,
  size: PixelSize,
}

/// A surfaceless EGL context that imports DMA-BUF frames.
///
/// Field order is drop order: GL objects go in `Drop`, then the context, the
/// display (with its GBM device) and the EGL instance. Every function
/// pointer in `gl` and the extension pointers come from `egl`, which the
/// guards share, so libEGL outlives them all.
pub(super) struct GpuCopier {
  gl: glow::Context,
  image_target_texture: ImageTargetTexture2D,
  query_modifiers: QueryDmaBufModifiers,
  imported: HashMap<i64, ImportedBuffer>,
  textures: HashMap<u32, OwnedTexture>,
  free_textures: Vec<u32>,
  next_texture_id: u32,
  /// Target of scaled read-backs, kept apart from the frame pool, whose
  /// textures all have the frame size.
  scaled: Option<OwnedTexture>,
  /// Which EGL platform answered (`gbm /dev/dri/renderD128 EGL 1.5`).
  platform: String,
  _context: Context,
  display: Display,
  egl: Rc<Egl>,
}

impl std::fmt::Debug for GpuCopier {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter.debug_struct("GpuCopier").field("platform", &self.platform).finish_non_exhaustive()
  }
}

impl GpuCopier {
  /// Opens a surfaceless GL context on the GBM platform of the render node,
  /// else on the EGL device platform, and makes it current on this thread.
  ///
  /// NOTICE(linux-egl-platform): the GBM platform failed `eglInitialize`
  /// (0x3001) inside the wlroots GPU Pod on neko-gpu-1 while the device
  /// platform worked (2026-10-22 probe, finding 16); the reverse order would
  /// lose the render node choice on hosts with several GPUs.
  ///
  /// NOTICE(linux-egl-1-5): the display is opened and images are created
  /// through core EGL 1.5 (`eglGetPlatformDisplay`, `eglCreateImage`), the
  /// typed calls of `khronos-egl`, instead of the `EXT`/`KHR` extension
  /// entry points. libEGL and the display must both offer 1.5; NVIDIA,
  /// Mesa and glvnd do.
  ///
  /// TODO(linux-egl-1-4): a host whose EGL display is only 1.4 now negotiates
  /// SHM. Resolve `eglCreateImageKHR` through `get_proc_address` for it once
  /// such a host needs DMA-BUF.
  pub(super) fn open() -> DriverResult<Self> {
    // SAFETY: loading the system EGL loader runs its constructors only; the
    // instance resolves the EGL 1.5 entry points with their `egl.h` types.
    let egl = Rc::new(unsafe { Egl::load_required_from_filename("libEGL.so.1") }.map_err(|error| match error {
      egl::LoadError::Library(error) => backend(format!("libEGL.so.1 could not be loaded: {error}")),
      error => backend(format!("libEGL.so.1 does not offer EGL 1.5: {error}")),
    })?);
    let init = |raw: Result<egl::Display, egl::Error>, what: &str, gbm: Option<GbmDevice>| -> Result<(Display, String), String> {
      let raw = raw.map_err(|error| format!("{what}: eglGetPlatformDisplay returned no display: 0x{:x}", egl::Int::from(error)))?;
      let (major, minor) = egl.initialize(raw).map_err(|error| format!("{what}: eglInitialize failed 0x{:x}", egl::Int::from(error)))?;
      // A device-platform display is shared by the process; see `Display`.
      let display = Display {
        raw,
        egl: egl.clone(),
        terminate: gbm.is_some(),
        _gbm: gbm,
      };
      if (major, minor) < (1, 5) {
        return Err(format!("{what}: EGL {major}.{minor} is older than 1.5"));
      }
      Ok((display, format!("{what} EGL {major}.{minor}")))
    };
    let mut failures = Vec::new();
    let mut opened = None;
    match GbmDevice::open() {
      Ok(gbm) => {
        // SAFETY: `gbm.device` is a live gbm_device for the GBM platform.
        let raw = unsafe { egl.get_platform_display(EGL_PLATFORM_GBM_KHR, gbm.device, &[egl::ATTRIB_NONE]) };
        let what = format!("gbm {}", gbm.node);
        match init(raw, &what, Some(gbm)) {
          Ok(display) => opened = Some(display),
          Err(error) => failures.push(error),
        }
      }
      Err(error) => failures.push(format!("gbm: {error}")),
    }
    if opened.is_none() {
      // TODO(linux-egl-device-match): the device platform takes the first
      // EGL device, not the one behind `AUV_EGL_RENDER_NODE`. Match
      // `EGL_DRM_RENDER_NODE_FILE_EXT` once a multi-GPU host needs it.
      match first_egl_device(&egl) {
        Ok(device) => {
          // SAFETY: `device` came from eglQueryDevicesEXT.
          match init(unsafe { egl.get_platform_display(EGL_PLATFORM_DEVICE_EXT, device, &[egl::ATTRIB_NONE]) }, "device", None) {
            Ok(display) => opened = Some(display),
            Err(error) => failures.push(error),
          }
        }
        Err(error) => failures.push(format!("device: {error}")),
      }
    }
    let Some((display, platform)) = opened else {
      return Err(backend(format!("no EGL display for DMA-BUF import ({})", failures.join("; "))));
    };
    let extensions = egl
      .query_string(Some(display.raw), egl::EXTENSIONS)
      .map_err(|error| backend(format!("eglQueryString(EGL_EXTENSIONS) failed: 0x{:x}", egl::Int::from(error))))?
      .to_string_lossy()
      .into_owned();
    for needed in [
      "EGL_EXT_image_dma_buf_import",
      "EGL_EXT_image_dma_buf_import_modifiers",
      "EGL_KHR_surfaceless_context",
      "EGL_KHR_no_config_context",
    ] {
      if !extensions.split(' ').any(|extension| extension == needed) {
        return Err(backend(format!("EGL display ({platform}) lacks {needed}")));
      }
    }
    // Desktop GL with no config and no surface, as the extensions above allow.
    egl.bind_api(egl::OPENGL_API).map_err(|error| backend(format!("eglBindAPI failed: 0x{:x}", egl::Int::from(error))))?;
    // NOTICE: `khronos-egl` has no `EGL_NO_CONFIG_KHR`; the
    // `EGL_KHR_no_config_context` extension defines it as a null config.
    // SAFETY: a null config is valid with `EGL_KHR_no_config_context`.
    let no_config = unsafe { egl::Config::from_ptr(null_mut()) };
    let raw_context = egl
      .create_context(display.raw, no_config, None, &[egl::NONE])
      .map_err(|error| backend(format!("eglCreateContext failed: 0x{:x}", egl::Int::from(error))))?;
    let context = Context {
      raw: raw_context,
      display: display.raw,
      egl: egl.clone(),
    };
    // The context belongs to `display`; surfaceless is allowed above.
    egl
      .make_current(display.raw, None, None, Some(context.raw))
      .map_err(|error| backend(format!("eglMakeCurrent failed: 0x{:x}", egl::Int::from(error))))?;
    for name in GL_FUNCTIONS {
      if egl.get_proc_address(name).is_none() {
        return Err(backend(format!("eglGetProcAddress({name}) returned null")));
      }
    }
    // SAFETY: the context is current on this thread, and every entry point
    // glow calls here resolved above (`GL_FUNCTIONS`).
    let gl =
      unsafe { glow::Context::from_loader_function(|name| egl.get_proc_address(name).map_or(null(), |function| function as *const c_void)) };
    // NOTICE(linux-egl-image-target): glow does not bind
    // `glEGLImageTargetTexture2DOES` (`GL_OES_EGL_image`), and `khronos-egl`
    // does not bind `eglQueryDmaBufModifiersEXT`; both are resolved here.
    // SAFETY: each type is the signature of its name per `gl2ext.h` and
    // `eglext.h`, and the context they need is current.
    let (image_target_texture, query_modifiers) = unsafe {
      (
        proc_address::<ImageTargetTexture2D>(&egl, "glEGLImageTargetTexture2DOES")?,
        proc_address::<QueryDmaBufModifiers>(&egl, "eglQueryDmaBufModifiersEXT")?,
      )
    };
    Ok(Self {
      gl,
      image_target_texture,
      query_modifiers,
      imported: HashMap::new(),
      textures: HashMap::new(),
      free_textures: Vec::new(),
      next_texture_id: 1,
      scaled: None,
      platform,
      _context: context,
      display,
      egl,
    })
  }

  pub(super) fn platform(&self) -> &str {
    &self.platform
  }

  /// Modifiers EGL can import into a `GL_TEXTURE_2D` for `fourcc`.
  /// External-only modifiers are left out: they can only be sampled through
  /// `GL_TEXTURE_EXTERNAL_OES`, which a framebuffer blit cannot read.
  pub(super) fn modifiers(&self, fourcc: u32) -> Vec<u64> {
    let mut count = 0;
    // SAFETY: a null array with max 0 asks for the count only.
    unsafe { (self.query_modifiers)(self.display.raw.as_ptr(), fourcc as egl::Int, 0, null_mut(), null_mut(), &mut count) };
    let Ok(len) = usize::try_from(count) else {
      return Vec::new();
    };
    let mut modifiers = vec![0_u64; len];
    let mut external = vec![0 as egl::Boolean; len];
    // SAFETY: both arrays hold `count` elements.
    unsafe {
      (self.query_modifiers)(self.display.raw.as_ptr(), fourcc as egl::Int, count, modifiers.as_mut_ptr(), external.as_mut_ptr(), &mut count)
    };
    modifiers
      .into_iter()
      .zip(external)
      .take(usize::try_from(count).unwrap_or(0))
      .filter(|(_, external)| *external == 0)
      .map(|(modifier, _)| modifier)
      .collect()
  }

  /// Copies `source` of the DMA-BUF into an owned RGBA8 texture of the same
  /// size and waits until the GPU finished reading the buffer, so PipeWire
  /// may hand it back to the producer. Returns the texture id for
  /// [`Self::read_rgba`] and [`Self::release`].
  ///
  /// `planes` are every plane of the buffer (multi-plane modifiers such as
  /// Intel CCS carry a second one); the import is cached under the first
  /// plane's fd until [`Self::forget`].
  ///
  /// NOTICE(linux-dmabuf-implicit-sync): the producer's rendering is ordered
  /// by implicit DMA-BUF sync; explicit sync (`SPA_META_SyncTimeline`) is not
  /// negotiated. The 2026-10-22 probe saw no stale frame in 1,798 wlroots
  /// frames and 1,277 GNOME frames on NVIDIA 610.57.
  ///
  /// TODO(linux-egl-fence): `glFinish` blocks the PipeWire thread for the
  /// copy. An EGL fence (`EGL_KHR_fence_sync`) waited before the buffer is
  /// queued back would let the worker go on; switch once the copy time shows
  /// up in frame latency.
  pub(super) fn copy(&mut self, planes: &[DmabufPlane], layout: DmabufLayout, source: PixelRect) -> DriverResult<u32> {
    let framebuffer = self.import(planes, layout)?;
    let size = PixelSize::new(source.width, source.height);
    let id = self.texture(size)?;
    let target = self.textures[&id].framebuffer;
    // SAFETY: both framebuffers are complete and belong to this context.
    unsafe {
      self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
      self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(target));
      self.gl.blit_framebuffer(
        gl_int(source.x),
        gl_int(source.y),
        gl_int(source.x + source.width),
        gl_int(source.y + source.height),
        0,
        0,
        gl_int(size.width),
        gl_int(size.height),
        glow::COLOR_BUFFER_BIT,
        glow::NEAREST,
      );
      self.gl.finish();
    }
    if let Err(error) = self.check("glBlitFramebuffer") {
      self.release(id);
      return Err(error);
    }
    Ok(id)
  }

  /// Reads an owned texture back as RGBA, scaled on the GPU to `size` when it
  /// is given and differs. Texel row 0 holds the buffer's first memory row
  /// (the image top) and the blit keeps texel rows, so no flip is needed.
  pub(super) fn read_rgba(&mut self, id: u32, size: Option<PixelSize>) -> DriverResult<image::RgbaImage> {
    let texture = self.textures.get(&id).ok_or_else(|| backend(format!("GPU frame texture {id} was released")))?;
    let (source_framebuffer, source_size) = (texture.framebuffer, texture.size);
    let size = size.unwrap_or(source_size);
    let framebuffer = if size == source_size {
      Some(source_framebuffer)
    } else {
      if self.scaled.as_ref().is_none_or(|scaled| scaled.size != size) {
        if let Some(previous) = self.scaled.take() {
          self.delete_owned(previous);
        }
        self.scaled = Some(self.create_owned(size)?);
      }
      let target = self.scaled.as_ref().map(|scaled| scaled.framebuffer);
      // SAFETY: both framebuffers are complete and belong to this context.
      unsafe {
        self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(source_framebuffer));
        self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target);
        self.gl.blit_framebuffer(
          0,
          0,
          gl_int(source_size.width),
          gl_int(source_size.height),
          0,
          0,
          gl_int(size.width),
          gl_int(size.height),
          glow::COLOR_BUFFER_BIT,
          glow::LINEAR,
        );
      }
      self.check("glBlitFramebuffer (scaled read)")?;
      target
    };
    let mut bytes = vec![0_u8; size.width as usize * size.height as usize * 4];
    // SAFETY: `bytes` holds width * height RGBA pixels with pack alignment 1.
    unsafe {
      self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, framebuffer);
      self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
      self.gl.read_pixels(
        0,
        0,
        gl_int(size.width),
        gl_int(size.height),
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        glow::PixelPackData::Slice(Some(&mut bytes)),
      );
    }
    self.check("glReadPixels")?;
    image::RgbaImage::from_raw(size.width, size.height, bytes).ok_or_else(|| backend("GPU read-back size does not match its pixels"))
  }

  /// Returns an owned texture to the pool.
  pub(super) fn release(&mut self, id: u32) {
    if self.textures.contains_key(&id) && !self.free_textures.contains(&id) {
      self.free_textures.push(id);
    }
  }

  /// Owned textures handed out and not yet released.
  pub(super) fn textures_in_use(&self) -> usize {
    self.textures.len() - self.free_textures.len()
  }

  /// Forgets the import of a PipeWire buffer that is being removed.
  pub(super) fn forget(&mut self, fd: i64) {
    if let Some(buffer) = self.imported.remove(&fd) {
      self.destroy_import(buffer);
    }
  }

  /// Drops every cached import, for a format change.
  pub(super) fn forget_all(&mut self) {
    for (_, buffer) in std::mem::take(&mut self.imported) {
      self.destroy_import(buffer);
    }
  }

  fn import(&mut self, planes: &[DmabufPlane], layout: DmabufLayout) -> DriverResult<glow::Framebuffer> {
    let Some(first) = planes.first() else {
      return Err(backend("a DMA-BUF buffer without planes"));
    };
    if planes.len() > PLANE_ATTRIBUTES.len() {
      return Err(backend(format!("a DMA-BUF buffer with {} planes; EGL imports at most 4", planes.len())));
    }
    if let Some(buffer) = self.imported.get(&first.fd) {
      if buffer.layout == layout {
        return Ok(buffer.framebuffer);
      }
      self.forget(first.fd);
    }
    let mut attributes = vec![
      egl::WIDTH,
      gl_int(layout.width),
      egl::HEIGHT,
      gl_int(layout.height),
      EGL_LINUX_DRM_FOURCC_EXT,
      layout.fourcc as egl::Int,
      egl::IMAGE_PRESERVED,
      egl::TRUE as egl::Int,
    ];
    for (plane, [fd, offset, pitch, modifier_lo, modifier_hi]) in planes.iter().zip(PLANE_ATTRIBUTES) {
      let plane_fd = egl::Int::try_from(plane.fd).map_err(|_| backend(format!("DMA-BUF fd {} is out of range", plane.fd)))?;
      attributes.extend([
        fd,
        plane_fd,
        offset,
        plane.offset as egl::Int,
        pitch,
        plane.stride as egl::Int,
      ]);
      // `DRM_FORMAT_MOD_INVALID`: "no explicit modifier" (`drm_fourcc.h`).
      if layout.modifier != u64::from(DrmModifier::Invalid) {
        attributes.extend([
          modifier_lo,
          (layout.modifier & 0xffff_ffff) as u32 as egl::Int,
          modifier_hi,
          (layout.modifier >> 32) as u32 as egl::Int,
        ]);
      }
    }
    attributes.push(egl::NONE);
    // NOTICE(linux-egl-image-attributes): the list is built as `EGLint`, as
    // the DMA-BUF import extensions define it, then sign-extended to the
    // `EGLAttrib` of core `eglCreateImage`. Implementations narrow it back to
    // `EGLint` (Mesa `_eglConvertAttribsToInt`), so a modifier half above
    // `i32::MAX` keeps its bits either way.
    let attributes = attributes.into_iter().map(|value| value as egl::Attrib).collect::<Vec<_>>();
    // SAFETY: a DMA-BUF import takes no context and no client buffer
    // (`EGL_EXT_image_dma_buf_import`), so both are null.
    let (no_context, no_buffer) = unsafe { (egl::Context::from_ptr(egl::NO_CONTEXT), egl::ClientBuffer::from_ptr(null_mut())) };
    let image = self.egl.create_image(self.display.raw, no_context, EGL_LINUX_DMA_BUF_EXT, no_buffer, &attributes).map_err(|error| {
      backend(format!(
        "eglCreateImage could not import DMA-BUF {}x{} fourcc 0x{:08x} modifier 0x{:x}: 0x{:x}",
        layout.width,
        layout.height,
        layout.fourcc,
        layout.modifier,
        egl::Int::from(error)
      ))
    })?;
    let (texture, framebuffer) = match self.create_names() {
      Ok(names) => names,
      Err(error) => {
        let _ = self.egl.destroy_image(self.display.raw, image);
        return Err(error);
      }
    };
    // SAFETY: GL objects of the current context; `image` is a live image of
    // this display.
    unsafe {
      self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
      (self.image_target_texture)(glow::TEXTURE_2D, image.as_ptr());
      self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
      self.gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
    }
    let buffer = ImportedBuffer {
      image,
      texture,
      framebuffer,
      layout,
    };
    // SAFETY: plain GL status query.
    let status = unsafe { self.gl.check_framebuffer_status(glow::READ_FRAMEBUFFER) };
    if let Err(error) = self.check("glEGLImageTargetTexture2DOES") {
      self.destroy_import(buffer);
      return Err(error);
    }
    if status != glow::FRAMEBUFFER_COMPLETE {
      self.destroy_import(buffer);
      return Err(backend(format!("the framebuffer over the DMA-BUF texture is incomplete: 0x{status:x}")));
    }
    self.imported.insert(first.fd, buffer);
    Ok(framebuffer)
  }

  fn texture(&mut self, size: PixelSize) -> DriverResult<u32> {
    if let Some(index) = self.free_textures.iter().position(|id| self.textures[id].size == size) {
      return Ok(self.free_textures.swap_remove(index));
    }
    // A free texture of another size is deleted rather than kept: sizes only
    // change with the stream format.
    if let Some(id) = self.free_textures.pop()
      && let Some(owned) = self.textures.remove(&id)
    {
      self.delete_owned(owned);
    }
    let owned = self.create_owned(size)?;
    let id = self.next_texture_id;
    self.next_texture_id = self.next_texture_id.wrapping_add(1).max(1);
    self.textures.insert(id, owned);
    Ok(id)
  }

  /// A new RGBA8 texture with a framebuffer to draw into and read from.
  fn create_owned(&self, size: PixelSize) -> DriverResult<OwnedTexture> {
    let (texture, framebuffer) = self.create_names()?;
    // SAFETY: GL objects of the current context.
    unsafe {
      self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
      self.gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, gl_int(size.width), gl_int(size.height));
      self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(framebuffer));
      self.gl.framebuffer_texture_2d(glow::DRAW_FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
    }
    let owned = OwnedTexture {
      texture,
      framebuffer,
      size,
    };
    // SAFETY: plain GL status query.
    let status = unsafe { self.gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) };
    if let Err(error) = self.check("glTexStorage2D") {
      self.delete_owned(owned);
      return Err(error);
    }
    if status != glow::FRAMEBUFFER_COMPLETE {
      self.delete_owned(owned);
      return Err(backend(format!("the RGBA8 frame framebuffer is incomplete: 0x{status:x}")));
    }
    Ok(owned)
  }

  /// A new texture and framebuffer name; neither is left behind when the
  /// other cannot be created.
  fn create_names(&self) -> DriverResult<(glow::Texture, glow::Framebuffer)> {
    // SAFETY: GL objects of the current context.
    unsafe {
      let texture = self.gl.create_texture().map_err(backend)?;
      match self.gl.create_framebuffer() {
        Ok(framebuffer) => Ok((texture, framebuffer)),
        Err(error) => {
          self.gl.delete_texture(texture);
          Err(backend(error))
        }
      }
    }
  }

  fn delete_owned(&self, owned: OwnedTexture) {
    // SAFETY: objects of the current context, deleted once.
    unsafe {
      self.gl.delete_framebuffer(owned.framebuffer);
      self.gl.delete_texture(owned.texture);
    }
  }

  fn destroy_import(&self, buffer: ImportedBuffer) {
    // SAFETY: objects of the current context, deleted once.
    unsafe {
      self.gl.delete_framebuffer(buffer.framebuffer);
      self.gl.delete_texture(buffer.texture);
    }
    // An image of this display, destroyed once.
    let _ = self.egl.destroy_image(self.display.raw, buffer.image);
  }

  fn check(&self, what: &str) -> DriverResult<()> {
    // SAFETY: plain GL error query.
    let error = unsafe { self.gl.get_error() };
    if error == glow::NO_ERROR {
      Ok(())
    } else {
      Err(backend(format!("{what} failed: GL error 0x{error:x}")))
    }
  }
}

impl Drop for GpuCopier {
  fn drop(&mut self) {
    self.forget_all();
    for (_, owned) in std::mem::take(&mut self.textures) {
      self.delete_owned(owned);
    }
    if let Some(scaled) = self.scaled.take() {
      self.delete_owned(scaled);
    }
    // The context, the display (then its GBM device) and the EGL instance
    // drop next, in that order.
  }
}

fn gl_int(value: u32) -> c_int {
  c_int::try_from(value).unwrap_or(c_int::MAX)
}

/// Resolves an EGL or GL extension entry point.
///
/// # Safety
/// `T` must be the function pointer type of `name` per the Khronos headers.
unsafe fn proc_address<T: Copy>(egl: &Egl, name: &str) -> DriverResult<T> {
  assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<extern "system" fn()>());
  let pointer = egl.get_proc_address(name).ok_or_else(|| backend(format!("eglGetProcAddress({name}) returned null")))?;
  // SAFETY: forwarded to the caller; the size matches (asserted above).
  Ok(unsafe { std::mem::transmute_copy(&pointer) })
}

/// The first device `eglQueryDevicesEXT` lists.
fn first_egl_device(egl: &Egl) -> DriverResult<*mut c_void> {
  // SAFETY: the signature of `eglQueryDevicesEXT` from `eglext.h`.
  let query_devices: QueryDevices = unsafe { proc_address(egl, "eglQueryDevicesEXT")? };
  let mut devices = [null_mut(); 8];
  let mut count = 0;
  // SAFETY: the array holds 8 device handles.
  unsafe { query_devices(devices.len() as egl::Int, devices.as_mut_ptr(), &mut count) };
  if count <= 0 {
    return Err(backend("eglQueryDevicesEXT found no device"));
  }
  Ok(devices[0])
}

fn first_render_node() -> Option<String> {
  let mut nodes = std::fs::read_dir("/dev/dri")
    .ok()?
    .filter_map(|entry| entry.ok())
    .map(|entry| entry.path())
    .filter(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("renderD")))
    .collect::<Vec<_>>();
  nodes.sort();
  nodes.first().map(|path| path.display().to_string())
}
