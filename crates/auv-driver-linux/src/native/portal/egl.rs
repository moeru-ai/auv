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
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr::{null, null_mut};

use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::PixelSize;
use libloading::Library;

use super::frame_layout::PixelRect;
use crate::error::backend;
use crate::native::dl::symbol;

type EglDisplay = *mut c_void;
type EglContext = *mut c_void;
type EglImage = *mut c_void;
type EglInt = i32;
type EglBoolean = c_uint;
type EglEnum = c_uint;

const EGL_EXTENSIONS: EglInt = 0x3055;
const EGL_OPENGL_API: EglEnum = 0x30A2;
const EGL_PLATFORM_GBM_KHR: EglEnum = 0x31D7;
const EGL_PLATFORM_DEVICE_EXT: EglEnum = 0x313F;
const EGL_LINUX_DMA_BUF_EXT: EglEnum = 0x3270;
const EGL_WIDTH: EglInt = 0x3057;
const EGL_HEIGHT: EglInt = 0x3056;
const EGL_NONE: EglInt = 0x3038;
const EGL_LINUX_DRM_FOURCC_EXT: EglInt = 0x3271;
const EGL_IMAGE_PRESERVED_KHR: EglInt = 0x30D2;
const EGL_TRUE: EglInt = 1;

/// Per-plane `(fd, offset, pitch, modifier lo, modifier hi)` attributes of
/// `EGL_EXT_image_dma_buf_import` and `EGL_EXT_image_dma_buf_import_modifiers`.
const PLANE_ATTRIBUTES: [[EglInt; 5]; 4] = [
  [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
  [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
  [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
  [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

const GL_TEXTURE_2D: c_uint = 0x0DE1;
const GL_RGBA: c_uint = 0x1908;
const GL_RGBA8: c_uint = 0x8058;
const GL_UNSIGNED_BYTE: c_uint = 0x1401;
const GL_PACK_ALIGNMENT: c_uint = 0x0D05;
const GL_READ_FRAMEBUFFER: c_uint = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: c_uint = 0x8CA9;
const GL_COLOR_ATTACHMENT0: c_uint = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: c_uint = 0x8CD5;
const GL_COLOR_BUFFER_BIT: c_uint = 0x4000;
const GL_NEAREST: c_uint = 0x2600;
const GL_LINEAR: c_uint = 0x2601;

/// `DRM_FORMAT_MOD_INVALID`: "no explicit modifier" (`drm_fourcc.h`).
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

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

type GetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type GetPlatformDisplay = unsafe extern "C" fn(EglEnum, *mut c_void, *const EglInt) -> EglDisplay;
type MakeCurrent = unsafe extern "C" fn(EglDisplay, *mut c_void, *mut c_void, EglContext) -> EglBoolean;

/// GL and EGL extension entry points, resolved through `eglGetProcAddress`.
struct GlFunctions {
  egl_get_error: unsafe extern "C" fn() -> EglInt,
  create_image: unsafe extern "C" fn(EglDisplay, EglContext, EglEnum, *mut c_void, *const EglInt) -> EglImage,
  destroy_image: unsafe extern "C" fn(EglDisplay, EglImage) -> EglBoolean,
  query_modifiers: unsafe extern "C" fn(EglDisplay, EglInt, EglInt, *mut u64, *mut EglBoolean, *mut EglInt) -> EglBoolean,
  image_target_texture: unsafe extern "C" fn(c_uint, EglImage),
  gen_textures: unsafe extern "C" fn(c_int, *mut c_uint),
  delete_textures: unsafe extern "C" fn(c_int, *const c_uint),
  bind_texture: unsafe extern "C" fn(c_uint, c_uint),
  tex_storage_2d: unsafe extern "C" fn(c_uint, c_int, c_uint, c_int, c_int),
  gen_framebuffers: unsafe extern "C" fn(c_int, *mut c_uint),
  delete_framebuffers: unsafe extern "C" fn(c_int, *const c_uint),
  bind_framebuffer: unsafe extern "C" fn(c_uint, c_uint),
  framebuffer_texture_2d: unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint, c_int),
  check_framebuffer: unsafe extern "C" fn(c_uint) -> c_uint,
  blit_framebuffer: unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint),
  read_pixels: unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_uint, c_uint, *mut c_void),
  pixel_store: unsafe extern "C" fn(c_uint, c_int),
  finish: unsafe extern "C" fn(),
  get_error: unsafe extern "C" fn() -> c_uint,
}

/// A GBM device on a render node, for the GBM EGL platform.
///
/// Field order is drop order: the device is destroyed in `Drop`, then the
/// render node fd closes, then libgbm unloads.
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
/// stays initialized, and libEGL stays loaded, until the process exits.
struct Display {
  raw: EglDisplay,
  terminate: Option<unsafe extern "C" fn(EglDisplay) -> EglBoolean>,
  _gbm: Option<GbmDevice>,
}

impl Drop for Display {
  fn drop(&mut self) {
    if let Some(terminate) = self.terminate {
      // SAFETY: initialized in `GpuCopier::open` on this node's own GBM
      // device, terminated once.
      unsafe { terminate(self.raw) };
    }
  }
}

/// A process-lifetime handle on libEGL, taken when a device-platform display
/// is used: that display is never terminated (see `Display`), so the driver
/// behind it must not be unloaded when the last `GpuCopier` drops.
static PROCESS_EGL: std::sync::OnceLock<Library> = std::sync::OnceLock::new();

/// A GL context current on the worker thread; released and destroyed on drop.
struct Context {
  display: EglDisplay,
  raw: EglContext,
  make_current: MakeCurrent,
  destroy: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
}

impl Drop for Context {
  fn drop(&mut self) {
    // SAFETY: the context belongs to `display`, which is still initialized
    // (it drops after this guard), and is destroyed once.
    unsafe {
      (self.make_current)(self.display, null_mut(), null_mut(), null_mut());
      (self.destroy)(self.display, self.raw);
    }
  }
}

struct ImportedBuffer {
  image: EglImage,
  texture: c_uint,
  framebuffer: c_uint,
  layout: DmabufLayout,
}

/// An owned RGBA8 texture holding one frame, with a framebuffer to read it.
struct OwnedTexture {
  texture: c_uint,
  framebuffer: c_uint,
  size: PixelSize,
}

/// A surfaceless EGL context that imports DMA-BUF frames.
///
/// Field order is drop order: GL objects go in `Drop`, then the context, the
/// display (with its GBM device) and the EGL library. Every function pointer
/// in `gl` and in the guards comes from `_egl_library`.
pub(super) struct GpuCopier {
  gl: GlFunctions,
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
  _egl_library: Library,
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
  pub(super) fn open() -> DriverResult<Self> {
    // SAFETY: loading the system EGL loader runs its constructors only.
    let egl_library =
      unsafe { Library::new("libEGL.so.1") }.map_err(|error| backend(format!("libEGL.so.1 could not be loaded: {error}")))?;
    // SAFETY: signatures from `egl.h`; `egl_library` outlives every pointer
    // (it is the last field of `Self` and the first local here).
    let (get_proc, initialize, terminate, egl_get_error) = unsafe {
      (
        symbol::<GetProcAddress>(&egl_library, "eglGetProcAddress")?,
        symbol::<unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean>(&egl_library, "eglInitialize")?,
        symbol::<unsafe extern "C" fn(EglDisplay) -> EglBoolean>(&egl_library, "eglTerminate")?,
        symbol::<unsafe extern "C" fn() -> EglInt>(&egl_library, "eglGetError")?,
      )
    };
    // SAFETY: the signature of `eglGetPlatformDisplayEXT` from `eglext.h`.
    let get_platform_display: GetPlatformDisplay = unsafe { proc_address(get_proc, "eglGetPlatformDisplayEXT")? };
    let init = |raw: EglDisplay, what: &str, gbm: Option<GbmDevice>| -> Result<(Display, String), String> {
      if raw.is_null() {
        return Err(format!("{what}: eglGetPlatformDisplayEXT returned no display"));
      }
      let (mut major, mut minor) = (0, 0);
      // SAFETY: `raw` came from eglGetPlatformDisplayEXT; out pointers are locals.
      if unsafe { initialize(raw, &mut major, &mut minor) } == 0 {
        // SAFETY: plain eglGetError.
        return Err(format!("{what}: eglInitialize failed 0x{:x}", unsafe { egl_get_error() }));
      }
      // A device-platform display is shared by the process; see `Display`.
      let terminate = gbm.is_some().then_some(terminate);
      Ok((
        Display {
          raw,
          terminate,
          _gbm: gbm,
        },
        format!("{what} EGL {major}.{minor}"),
      ))
    };
    let mut failures = Vec::new();
    let mut opened = None;
    match GbmDevice::open() {
      Ok(gbm) => {
        // SAFETY: `gbm.device` is a live gbm_device for the GBM platform.
        let raw = unsafe { get_platform_display(EGL_PLATFORM_GBM_KHR, gbm.device, null()) };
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
      // SAFETY: `get_proc` resolves `eglQueryDevicesEXT` from `eglext.h`.
      match unsafe { first_egl_device(get_proc) } {
        // SAFETY: `device` came from eglQueryDevicesEXT.
        Ok(device) => match init(unsafe { get_platform_display(EGL_PLATFORM_DEVICE_EXT, device, null()) }, "device", None) {
          Ok(display) => {
            // SAFETY: loading the already loaded libEGL again only bumps its
            // reference count.
            if let Ok(library) = unsafe { Library::new("libEGL.so.1") } {
              let _ = PROCESS_EGL.set(library);
            }
            opened = Some(display);
          }
          Err(error) => failures.push(error),
        },
        Err(error) => failures.push(format!("device: {error}")),
      }
    }
    let Some((display, platform)) = opened else {
      return Err(backend(format!("no EGL display for DMA-BUF import ({})", failures.join("; "))));
    };
    // SAFETY: signatures from `egl.h`.
    let (query_string, bind_api, create_context, make_current, destroy_context) = unsafe {
      (
        symbol::<unsafe extern "C" fn(EglDisplay, EglInt) -> *const c_char>(&egl_library, "eglQueryString")?,
        symbol::<unsafe extern "C" fn(EglEnum) -> EglBoolean>(&egl_library, "eglBindAPI")?,
        symbol::<unsafe extern "C" fn(EglDisplay, *mut c_void, EglContext, *const EglInt) -> EglContext>(&egl_library, "eglCreateContext")?,
        symbol::<MakeCurrent>(&egl_library, "eglMakeCurrent")?,
        symbol::<unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean>(&egl_library, "eglDestroyContext")?,
      )
    };
    // SAFETY: an initialized display answers EGL_EXTENSIONS with a static string.
    let extensions = unsafe { CStr::from_ptr(query_string(display.raw, EGL_EXTENSIONS)) }.to_string_lossy().into_owned();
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
    // SAFETY: desktop GL with no config and no surface, as the extensions above allow.
    let raw_context = unsafe {
      bind_api(EGL_OPENGL_API);
      create_context(display.raw, null_mut(), null_mut(), [EGL_NONE].as_ptr())
    };
    if raw_context.is_null() {
      // SAFETY: plain eglGetError.
      return Err(backend(format!("eglCreateContext failed: 0x{:x}", unsafe { egl_get_error() })));
    }
    let context = Context {
      display: display.raw,
      raw: raw_context,
      make_current,
      destroy: destroy_context,
    };
    // SAFETY: the context belongs to `display`; surfaceless is allowed above.
    if unsafe { make_current(display.raw, null_mut(), null_mut(), context.raw) } == 0 {
      // SAFETY: plain eglGetError.
      return Err(backend(format!("eglMakeCurrent failed: 0x{:x}", unsafe { egl_get_error() })));
    }
    // SAFETY: every name below has the signature of its field per the
    // Khronos headers, and the context they need is current.
    let gl = unsafe {
      GlFunctions {
        egl_get_error,
        create_image: proc_address(get_proc, "eglCreateImageKHR")?,
        destroy_image: proc_address(get_proc, "eglDestroyImageKHR")?,
        query_modifiers: proc_address(get_proc, "eglQueryDmaBufModifiersEXT")?,
        image_target_texture: proc_address(get_proc, "glEGLImageTargetTexture2DOES")?,
        gen_textures: proc_address(get_proc, "glGenTextures")?,
        delete_textures: proc_address(get_proc, "glDeleteTextures")?,
        bind_texture: proc_address(get_proc, "glBindTexture")?,
        tex_storage_2d: proc_address(get_proc, "glTexStorage2D")?,
        gen_framebuffers: proc_address(get_proc, "glGenFramebuffers")?,
        delete_framebuffers: proc_address(get_proc, "glDeleteFramebuffers")?,
        bind_framebuffer: proc_address(get_proc, "glBindFramebuffer")?,
        framebuffer_texture_2d: proc_address(get_proc, "glFramebufferTexture2D")?,
        check_framebuffer: proc_address(get_proc, "glCheckFramebufferStatus")?,
        blit_framebuffer: proc_address(get_proc, "glBlitFramebuffer")?,
        read_pixels: proc_address(get_proc, "glReadPixels")?,
        pixel_store: proc_address(get_proc, "glPixelStorei")?,
        finish: proc_address(get_proc, "glFinish")?,
        get_error: proc_address(get_proc, "glGetError")?,
      }
    };
    Ok(Self {
      gl,
      imported: HashMap::new(),
      textures: HashMap::new(),
      free_textures: Vec::new(),
      next_texture_id: 1,
      scaled: None,
      platform,
      _context: context,
      display,
      _egl_library: egl_library,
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
    unsafe { (self.gl.query_modifiers)(self.display.raw, fourcc as EglInt, 0, null_mut(), null_mut(), &mut count) };
    let Ok(len) = usize::try_from(count) else {
      return Vec::new();
    };
    let mut modifiers = vec![0_u64; len];
    let mut external = vec![0 as EglBoolean; len];
    // SAFETY: both arrays hold `count` elements.
    unsafe {
      (self.gl.query_modifiers)(self.display.raw, fourcc as EglInt, count, modifiers.as_mut_ptr(), external.as_mut_ptr(), &mut count)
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
      (self.gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, framebuffer);
      (self.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, target);
      (self.gl.blit_framebuffer)(
        gl_int(source.x),
        gl_int(source.y),
        gl_int(source.x + source.width),
        gl_int(source.y + source.height),
        0,
        0,
        gl_int(size.width),
        gl_int(size.height),
        GL_COLOR_BUFFER_BIT,
        GL_NEAREST,
      );
      (self.gl.finish)();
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
      source_framebuffer
    } else {
      if self.scaled.as_ref().is_none_or(|scaled| scaled.size != size) {
        if let Some(previous) = self.scaled.take() {
          self.delete_owned(previous);
        }
        self.scaled = Some(self.create_owned(size)?);
      }
      let target = self.scaled.as_ref().map_or(0, |scaled| scaled.framebuffer);
      // SAFETY: both framebuffers are complete and belong to this context.
      unsafe {
        (self.gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, source_framebuffer);
        (self.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, target);
        (self.gl.blit_framebuffer)(
          0,
          0,
          gl_int(source_size.width),
          gl_int(source_size.height),
          0,
          0,
          gl_int(size.width),
          gl_int(size.height),
          GL_COLOR_BUFFER_BIT,
          GL_LINEAR,
        );
      }
      self.check("glBlitFramebuffer (scaled read)")?;
      target
    };
    let mut bytes = vec![0_u8; size.width as usize * size.height as usize * 4];
    // SAFETY: `bytes` holds width * height RGBA pixels with pack alignment 1.
    unsafe {
      (self.gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, framebuffer);
      (self.gl.pixel_store)(GL_PACK_ALIGNMENT, 1);
      (self.gl.read_pixels)(0, 0, gl_int(size.width), gl_int(size.height), GL_RGBA, GL_UNSIGNED_BYTE, bytes.as_mut_ptr().cast());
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

  fn import(&mut self, planes: &[DmabufPlane], layout: DmabufLayout) -> DriverResult<c_uint> {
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
      EGL_WIDTH,
      gl_int(layout.width),
      EGL_HEIGHT,
      gl_int(layout.height),
      EGL_LINUX_DRM_FOURCC_EXT,
      layout.fourcc as EglInt,
      EGL_IMAGE_PRESERVED_KHR,
      EGL_TRUE,
    ];
    for (plane, [fd, offset, pitch, modifier_lo, modifier_hi]) in planes.iter().zip(PLANE_ATTRIBUTES) {
      let plane_fd = EglInt::try_from(plane.fd).map_err(|_| backend(format!("DMA-BUF fd {} is out of range", plane.fd)))?;
      attributes.extend([
        fd,
        plane_fd,
        offset,
        plane.offset as EglInt,
        pitch,
        plane.stride as EglInt,
      ]);
      if layout.modifier != DRM_FORMAT_MOD_INVALID {
        attributes.extend([
          modifier_lo,
          (layout.modifier & 0xffff_ffff) as u32 as EglInt,
          modifier_hi,
          (layout.modifier >> 32) as u32 as EglInt,
        ]);
      }
    }
    attributes.push(EGL_NONE);
    // SAFETY: a DMA-BUF import takes no context and no client buffer; the
    // attribute list ends with EGL_NONE.
    let image = unsafe { (self.gl.create_image)(self.display.raw, null_mut(), EGL_LINUX_DMA_BUF_EXT, null_mut(), attributes.as_ptr()) };
    if image.is_null() {
      return Err(backend(format!(
        "eglCreateImageKHR could not import DMA-BUF {}x{} fourcc 0x{:08x} modifier 0x{:x}: 0x{:x}",
        layout.width,
        layout.height,
        layout.fourcc,
        layout.modifier,
        // SAFETY: plain eglGetError.
        unsafe { (self.gl.egl_get_error)() }
      )));
    }
    let (mut texture, mut framebuffer) = (0, 0);
    // SAFETY: GL objects of the current context.
    unsafe {
      (self.gl.gen_textures)(1, &mut texture);
      (self.gl.bind_texture)(GL_TEXTURE_2D, texture);
      (self.gl.image_target_texture)(GL_TEXTURE_2D, image);
      (self.gl.gen_framebuffers)(1, &mut framebuffer);
      (self.gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, framebuffer);
      (self.gl.framebuffer_texture_2d)(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    }
    let buffer = ImportedBuffer {
      image,
      texture,
      framebuffer,
      layout,
    };
    // SAFETY: plain GL status query.
    let status = unsafe { (self.gl.check_framebuffer)(GL_READ_FRAMEBUFFER) };
    if let Err(error) = self.check("glEGLImageTargetTexture2DOES") {
      self.destroy_import(buffer);
      return Err(error);
    }
    if status != GL_FRAMEBUFFER_COMPLETE {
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
    let (mut texture, mut framebuffer) = (0, 0);
    // SAFETY: GL objects of the current context.
    unsafe {
      (self.gl.gen_textures)(1, &mut texture);
      (self.gl.bind_texture)(GL_TEXTURE_2D, texture);
      (self.gl.tex_storage_2d)(GL_TEXTURE_2D, 1, GL_RGBA8, gl_int(size.width), gl_int(size.height));
      (self.gl.gen_framebuffers)(1, &mut framebuffer);
      (self.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, framebuffer);
      (self.gl.framebuffer_texture_2d)(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    }
    let owned = OwnedTexture {
      texture,
      framebuffer,
      size,
    };
    // SAFETY: plain GL status query.
    let status = unsafe { (self.gl.check_framebuffer)(GL_DRAW_FRAMEBUFFER) };
    if let Err(error) = self.check("glTexStorage2D") {
      self.delete_owned(owned);
      return Err(error);
    }
    if status != GL_FRAMEBUFFER_COMPLETE {
      self.delete_owned(owned);
      return Err(backend(format!("the RGBA8 frame framebuffer is incomplete: 0x{status:x}")));
    }
    Ok(owned)
  }

  fn delete_owned(&self, owned: OwnedTexture) {
    // SAFETY: objects of the current context, deleted once.
    unsafe {
      (self.gl.delete_framebuffers)(1, &owned.framebuffer);
      (self.gl.delete_textures)(1, &owned.texture);
    }
  }

  fn destroy_import(&self, buffer: ImportedBuffer) {
    // SAFETY: objects of the current context and display, deleted once.
    unsafe {
      (self.gl.delete_framebuffers)(1, &buffer.framebuffer);
      (self.gl.delete_textures)(1, &buffer.texture);
      (self.gl.destroy_image)(self.display.raw, buffer.image);
    }
  }

  fn check(&self, what: &str) -> DriverResult<()> {
    // SAFETY: plain GL error query.
    let error = unsafe { (self.gl.get_error)() };
    if error == 0 {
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
    // The context, the display (then its GBM device) and the library drop
    // next, in that order.
  }
}

fn gl_int(value: u32) -> c_int {
  c_int::try_from(value).unwrap_or(c_int::MAX)
}

/// Resolves an EGL or GL entry point.
///
/// # Safety
/// `T` must be the function pointer type of `name` per the Khronos headers.
unsafe fn proc_address<T: Copy>(get_proc: GetProcAddress, name: &str) -> DriverResult<T> {
  assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
  let name_c = CString::new(name).map_err(|error| backend(error.to_string()))?;
  // SAFETY: eglGetProcAddress accepts any NUL-terminated name.
  let pointer = unsafe { get_proc(name_c.as_ptr()) };
  if pointer.is_null() {
    return Err(backend(format!("eglGetProcAddress({name}) returned null")));
  }
  // SAFETY: forwarded to the caller; the size matches (asserted above).
  Ok(unsafe { std::mem::transmute_copy(&pointer) })
}

/// The first device `eglQueryDevicesEXT` lists.
///
/// # Safety
/// `get_proc` must be `eglGetProcAddress`.
unsafe fn first_egl_device(get_proc: GetProcAddress) -> DriverResult<*mut c_void> {
  // SAFETY: the signature of `eglQueryDevicesEXT` from `eglext.h`.
  let query_devices: unsafe extern "C" fn(EglInt, *mut *mut c_void, *mut EglInt) -> EglBoolean =
    unsafe { proc_address(get_proc, "eglQueryDevicesEXT")? };
  let mut devices = [null_mut(); 8];
  let mut count = 0;
  // SAFETY: the array holds 8 device handles.
  unsafe { query_devices(devices.len() as EglInt, devices.as_mut_ptr(), &mut count) };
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
