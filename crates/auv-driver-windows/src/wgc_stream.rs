//! A continuously drained Windows.Graphics.Capture stream for one capture item.
//!
//! A frame pool is a FIFO: it hands out its oldest queued frame, and once its buffers are full
//! the compositor drops newer frames. The former on-demand pool returned pre-click and intermediate
//! frames before converging on the third read. See `2026-10-10-windows-background-session.md`.
//! Both background sessions and on-demand window/display images now use this continuously drained
//! stream, so an idle caller does not fill the pool with old frames.
//!
//! A [`FrameStream`] drains its pool the moment each frame arrives, keeps only the newest
//! frame as a GPU texture, and counts it. A read copies that newest frame to the CPU, or answers
//! [`FrameUpdate::Unchanged`] when nothing has arrived since the previous read and copies nothing.
//! This is the latest received frame; it does not prove that a pending application action has
//! already painted or that a frame was produced after a request began. A background session keeps
//! one stream per window and need not renegotiate when switching readers. Minimized windows deliver
//! no frames; the caller checks for that before reading and never restores them.
//!
//! A stream is bound to the window's capture region as it was when the stream opened. When that
//! region changes size, the stream stops with [`StreamError::Resized`] and its owner opens a new
//! one, because recreating the frame pool in place keeps the old origin (see `Shared::store`).
//! A resident capture stream (`crate::capture_stream`, opened with [`FrameStream::open_resident`])
//! instead follows a size change in place with `Direct3D11CaptureFramePool::Recreate` while the
//! window's invisible border is the one it opened with, and only then ends with `Resized` (see
//! [`super::stream_policy::resize_action`]). Background sessions and on-demand captures keep the
//! reopen-only rule.
//!
//! Each frame is copied out of the WGC pool into a texture of the stream's own [`TexturePool`],
//! so a read copies that texture to the CPU without holding up the next arriving frame, and the
//! texture is reused once no reader holds it. Every stored frame carries its WGC
//! `SystemRelativeTime` and its arrival time, both in host QueryPerformanceCounter nanoseconds.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use auv_driver_common::FramePixels;
use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::Insets;
use image::RgbaImage;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
  D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
  D3D11_TEXTURE2D_DESC, D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::core::{HRESULT, Interface};

use super::native::{D3dContext, get_or_init_d3d_context, item_for_window};
use super::stream_policy::{
  FrameFit, IdleTextures, ResizeAction, SessionSettings, Wake, frame_fit, qpc_to_ns, resize_action, system_relative_time_ns,
};
use super::{FrameUpdate, StreamError};
use crate::error::{backend, invalid_input};

/// Buffers in the frame pool: one the compositor writes while the handler copies the other.
///
/// NOTICE: the handler copies every frame into the stream's own `TexturePool` before it returns,
/// so no WGC buffer is held past `FrameArrived` and a third buffer is never used. Two is the norm
/// for that pattern: OBS (`libobs-winrt/winrt-capture.cpp:409`), Sunshine
/// (`src/platform/windows/display_wgc.cpp:142`) and `robmikh/Win32CaptureSample`
/// (`SimpleCapture.cpp:46`). Raise it only if a consumer holds a WGC surface itself across an
/// asynchronous step (for example an encoder reading the surface without a copy).
const BUFFERS: i32 = 2;

/// Idle textures a stream keeps for reuse. The newest-frame slot and one read in flight hold at
/// most two textures at once, so a third idle one would never be taken.
const POOL_IDLE: usize = 2;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Now on the host QueryPerformanceCounter, in nanoseconds: the clock WGC `SystemRelativeTime`
/// is reported on (see [`system_relative_time_ns`]).
fn qpc_now_ns() -> i64 {
  static FREQUENCY: OnceLock<i64> = OnceLock::new();
  let frequency = *FREQUENCY.get_or_init(|| {
    let mut frequency = 0i64;
    // SAFETY: a valid out pointer. The call cannot fail on Windows XP and later; a failure leaves
    // 0, which `qpc_to_ns` maps to 0.
    let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
    frequency
  });
  let mut counter = 0i64;
  // SAFETY: a valid out pointer; the call cannot fail on Windows XP and later.
  let _ = unsafe { QueryPerformanceCounter(&mut counter) };
  qpc_to_ns(counter, frequency)
}

/// Textures a stream copies frames into, recycled when the last reference to a frame drops. WGC
/// reuses its own frame-pool buffers as soon as the callback releases a frame, so a frame read
/// after the callback must be copied out of them.
struct TexturePool {
  d3d: Arc<D3dContext>,
  /// One lock for the size and the idle list, so an old-size return cannot race a resize.
  idle: Mutex<IdleTextures<ID3D11Texture2D>>,
  /// Staging texture for CPU reads, and the size it was made for. Held while mapped.
  staging: Mutex<Option<((u32, u32), ID3D11Texture2D)>>,
}

// SAFETY: the D3D11 device and the textures made from it are free-threaded. The immediate context
// is not, and every use of it goes through `D3dContext::context`'s mutex. The rest is mutexes.
unsafe impl Send for TexturePool {}
unsafe impl Sync for TexturePool {}

/// One frame copied out of the WGC pool. Returns its texture to the pool when dropped.
struct PooledTexture {
  texture: Option<ID3D11Texture2D>,
  size: (u32, u32),
  pool: Weak<TexturePool>,
}

// SAFETY: as for `TexturePool`; the texture is only read through the context mutex.
unsafe impl Send for PooledTexture {}
unsafe impl Sync for PooledTexture {}

impl Drop for PooledTexture {
  fn drop(&mut self) {
    if let (Some(texture), Some(pool)) = (self.texture.take(), self.pool.upgrade()) {
      lock(&pool.idle).give_back(self.size, texture);
    }
  }
}

impl PooledTexture {
  fn texture(&self) -> &ID3D11Texture2D {
    self.texture.as_ref().expect("a pooled texture holds its texture until dropped")
  }
}

impl TexturePool {
  fn new(d3d: Arc<D3dContext>) -> Arc<Self> {
    Arc::new(Self {
      d3d,
      idle: Mutex::new(IdleTextures::new(POOL_IDLE)),
      staging: Mutex::new(None),
    })
  }

  fn texture(&self, width: u32, height: u32, usage: D3D11_USAGE, cpu_access: u32) -> Result<ID3D11Texture2D, String> {
    let description = D3D11_TEXTURE2D_DESC {
      Width: width,
      Height: height,
      MipLevels: 1,
      ArraySize: 1,
      Format: DXGI_FORMAT_B8G8R8A8_UNORM,
      SampleDesc: DXGI_SAMPLE_DESC {
        Count: 1,
        Quality: 0,
      },
      Usage: usage,
      // A default-usage frame is the input of the stream encoder's D3D11 video processor
      // (`video_encoder.rs`), which needs a bindable resource; staging textures take no flags.
      // The pair matches what WGC's own frame-pool surfaces carry.
      BindFlags: if usage == D3D11_USAGE_DEFAULT {
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32
      } else {
        0
      },
      CPUAccessFlags: cpu_access,
      MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: a valid description and a writable out parameter; the device is free-threaded.
    unsafe { self.d3d.device.CreateTexture2D(&description, None, Some(&mut texture)) }
      .map_err(|error| format!("CreateTexture2D failed: {error}"))?;
    texture.ok_or_else(|| "CreateTexture2D returned no texture".to_string())
  }

  /// Copies `source` into a texture of this pool.
  fn copy(self: &Arc<Self>, source: &ID3D11Texture2D, size: (u32, u32)) -> Result<PooledTexture, String> {
    let reused = lock(&self.idle).take(size);
    let texture = match reused {
      Some(texture) => texture,
      None => self.texture(size.0, size.1, D3D11_USAGE_DEFAULT, 0)?,
    };
    let context = lock(&self.d3d.context);
    // SAFETY: both textures are live, the same size and format; the context mutex is held.
    unsafe { context.CopyResource(&texture, source) };
    drop(context);
    Ok(PooledTexture {
      texture: Some(texture),
      size,
      pool: Arc::downgrade(self),
    })
  }

  /// Reads `frame` back to CPU RGBA.
  fn read_rgba(&self, frame: &PooledTexture) -> Result<RgbaImage, String> {
    let (width, height) = frame.size;
    let mut staging = lock(&self.staging);
    if staging.as_ref().is_none_or(|(size, _)| *size != frame.size) {
      *staging = Some((frame.size, self.texture(width, height, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32)?));
    }
    let (_, staging) = staging.as_ref().expect("staging texture was just ensured");
    let context = lock(&self.d3d.context);
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: both textures are live and the same size; the context mutex is held, so no other
    // thread uses the immediate context while the staging texture is mapped, and the staging
    // mutex keeps other readers off this staging texture.
    unsafe {
      context.CopyResource(staging, frame.texture());
      let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
      context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|error| format!("Map failed: {error}"))?;
      if mapped.pData.is_null() {
        context.Unmap(staging, 0);
        return Err("a mapped staging texture had no data".into());
      }
      let pitch = mapped.RowPitch as usize;
      let row_bytes = width as usize * 4;
      for (row, target) in rgba.chunks_exact_mut(row_bytes).enumerate() {
        let source = std::slice::from_raw_parts((mapped.pData as *const u8).add(row * pitch), row_bytes);
        for (pixel, out) in source.as_chunks::<4>().0.iter().zip(target.as_chunks_mut::<4>().0) {
          // BGRA to RGBA: swap the first and third bytes.
          let value = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
          let swapped = (value & 0xFF00_FF00) | ((value << 16) & 0x00FF_0000) | ((value >> 16) & 0x0000_00FF);
          out.copy_from_slice(&swapped.to_le_bytes());
        }
      }
      context.Unmap(staging, 0);
    }
    drop(context);
    RgbaImage::from_raw(width, height, rgba).ok_or_else(|| "the frame did not fit its image buffer".to_string())
  }
}

/// The pixels of one resident stream frame: a texture of the stream's pool, read back to the CPU
/// only when a consumer asks. The stream encoder reads the texture itself ([`frame_texture`]).
struct WgcFramePixels {
  frame: Arc<PooledTexture>,
  pool: Arc<TexturePool>,
}

/// The GPU texture behind one stream frame, for an encoder that reads it without a CPU copy.
pub(crate) struct FrameTexture {
  pub(crate) texture: ID3D11Texture2D,
  pub(crate) size: (u32, u32),
  /// The device the texture lives on; an encoder can only read it on the same device.
  pub(crate) device: Arc<D3dContext>,
}

/// The texture behind a frame of a stream opened here, or `None` for frames from any other
/// source.
///
/// NOTICE: the returned texture is not held out of the pool. Once the frame's last `StreamFrame`
/// drops, the pool may copy a newer frame into it. That is safe for work queued on the device's
/// immediate context before the drop (the encoder's video-processor blit): the GPU runs
/// immediate-context work in submission order, so the later copy cannot overtake the read.
pub(crate) fn frame_texture(pixels: &dyn FramePixels) -> Option<FrameTexture> {
  let pixels = pixels.as_any().downcast_ref::<WgcFramePixels>()?;
  Some(FrameTexture {
    texture: pixels.frame.texture().clone(),
    size: pixels.frame.size,
    device: Arc::clone(&pixels.pool.d3d),
  })
}

/// A stream texture pool fed from plain textures, for encoder tests that have no window to
/// capture. Frames go through the same pool copy, recycling and bind flags as WGC frames.
#[cfg(test)]
pub(crate) struct TestFramePool(Arc<TexturePool>);

#[cfg(test)]
impl TestFramePool {
  pub(crate) fn new(d3d: Arc<D3dContext>) -> Self {
    Self(TexturePool::new(d3d))
  }

  /// A frame holding a pool copy of `source`.
  pub(crate) fn frame(&self, source: &ID3D11Texture2D, size: (u32, u32)) -> Arc<dyn FramePixels> {
    let frame = self.0.copy(source, size).expect("copying a test texture into a stream pool");
    Arc::new(WgcFramePixels {
      frame: Arc::new(frame),
      pool: Arc::clone(&self.0),
    })
  }
}

impl FramePixels for WgcFramePixels {
  fn to_rgba(&self) -> DriverResult<RgbaImage> {
    self.pool.read_rgba(&self.frame).map_err(backend)
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

/// The newest frame of a resident stream, for its owner.
pub(crate) struct NewestFrame {
  /// The stream's frame number: strictly increasing over stored frames.
  pub(crate) number: u64,
  pub(crate) pixel_size: (u32, u32),
  pub(crate) source_time_ns: Option<i64>,
  pub(crate) arrival_time_ns: i64,
  pub(crate) pixels: Arc<dyn FramePixels>,
}

/// How a resident stream follows a resize in place, and whom it wakes.
struct Follow {
  hwnd: isize,
  /// The window's invisible border when the stream opened; `None` when it could not be read.
  opened_border: Option<Insets>,
  wake: Arc<Wake>,
}

/// The newest stored frame and its times.
#[derive(Clone)]
struct StoredFrame {
  texture: Arc<PooledTexture>,
  source_time_ns: Option<i64>,
  arrival_time_ns: i64,
}

struct Shared {
  pool: Arc<TexturePool>,
  /// Frames stored so far; each replaced the newest. Bumped under `inner`.
  frames: AtomicU64,
  closed: AtomicBool,
  /// The capture region changed size in a way this stream does not follow; no frame after that
  /// is stored.
  resized: AtomicBool,
  /// Frame pools recreated in place after a size change.
  recreates: AtomicU64,
  failure: Mutex<Option<String>>,
  inner: Mutex<Inner>,
  first_frame: Condvar,
  /// Set for a resident stream; `None` keeps the reopen-only rule.
  follow: Option<Follow>,
}

struct Inner {
  /// Content size the pool is currently sized for.
  size: SizeInt32,
  newest: Option<StoredFrame>,
  /// Frame number the previous read returned.
  delivered: u64,
  /// When the pool was last recreated, until a frame at the new size is stored.
  recreated_at: Option<Instant>,
}

// SAFETY: the D3D11 device and the textures made from it are free-threaded. The immediate context
// is not, and every use of it goes through `D3dContext::context`'s mutex. The rest is atomics and
// mutexes.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

pub struct FrameStream {
  shared: Arc<Shared>,
  frame_pool: Direct3D11CaptureFramePool,
  session: GraphicsCaptureSession,
}

// SAFETY: WinRT capture objects are agile and thread-safe; the stream's mutable state is behind
// `Shared`'s locks.
unsafe impl Send for FrameStream {}
unsafe impl Sync for FrameStream {}

impl Shared {
  /// Wakes readers waiting for a first frame and a resident stream's owner.
  fn wake_owner(&self) {
    self.first_frame.notify_all();
    if let Some(follow) = &self.follow {
      follow.wake.notify();
    }
  }

  fn fail(&self, message: String) {
    let mut failure = lock(&self.failure);
    if failure.is_none() {
      *failure = Some(message);
    }
    drop(failure);
    self.wake_owner();
  }

  /// Runs on a capture thread-pool thread each time the compositor delivers a frame.
  fn on_frame_arrived(&self, pool: &Direct3D11CaptureFramePool) {
    // Taken before draining, so the arrival time does not include this handler's own work.
    let arrival_time_ns = qpc_now_ns();
    // Take everything queued and keep the newest: an older frame is already out of date, and
    // dropping it returns its buffer to the pool.
    let mut newest: Option<Direct3D11CaptureFrame> = None;
    loop {
      match pool.TryGetNextFrame() {
        Ok(frame) => newest = Some(frame),
        // An empty pool comes back as S_OK with a null frame, which windows-rs reports as this.
        Err(error) if error.code() == HRESULT(0) => break,
        Err(error) => {
          self.fail(format!("TryGetNextFrame failed: {error}"));
          return;
        }
      }
    }
    if let Some(frame) = newest
      && let Err(message) = self.store(pool, &frame, arrival_time_ns)
    {
      self.fail(message);
    }
  }

  fn store(&self, pool: &Direct3D11CaptureFramePool, frame: &Direct3D11CaptureFrame, arrival_time_ns: i64) -> Result<(), String> {
    let content = frame.ContentSize().map_err(|error| format!("ContentSize failed: {error}"))?;
    // A missing time does not fail the stream: the pixels are still the newest frame.
    let source_time_ns = frame.SystemRelativeTime().ok().map(|time| system_relative_time_ns(time.Duration));
    let surface = frame.Surface().map_err(|error| format!("frame Surface failed: {error}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|error| format!("surface is not a DXGI interface: {error}"))?;
    // SAFETY: the surface wraps a D3D11 texture, which is what this interface yields.
    let source: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|error| format!("no texture behind the frame: {error}"))?;
    let mut description = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: a live texture and a writable description.
    unsafe { source.GetDesc(&mut description) };
    // HDR tonemapping guard: fail explicitly on non-B8G8R8A8 formats.
    if description.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
      return Err(format!("unsupported pixel format {:?}: window frames are expected as B8G8R8A8", description.Format));
    }

    let mut inner = lock(&self.inner);
    if let Some(follow) = &self.follow {
      let pool_size = (inner.size.Width as u32, inner.size.Height as u32);
      match frame_fit(pool_size, (content.Width, content.Height), (description.Width, description.Height)) {
        FrameFit::Fits => {}
        FrameFit::Stale => return Ok(()),
        FrameFit::Resized => {
          let minimized = crate::window::probe_window(follow.hwnd).minimized;
          match resize_action(minimized, follow.opened_border, crate::window::invisible_border_of(follow.hwnd)) {
            ResizeAction::Ignore => return Ok(()),
            ResizeAction::Recreate => {
              // The frame in hand still has the old pool's size and is dropped. Release its buffer
              // before the pool is recreated, as ScreenCapture.NET does.
              let _ = frame.Close();
              pool
                .Recreate(&self.pool.d3d.winrt_device, DirectXPixelFormat::B8G8R8A8UIntNormalized, BUFFERS, content)
                .map_err(|error| format!("Recreate failed: {error}"))?;
              inner.size = content;
              inner.recreated_at = Some(Instant::now());
              self.recreates.fetch_add(1, Ordering::Relaxed);
              return Ok(());
            }
            ResizeAction::Reopen => {
              drop(inner);
              self.resized.store(true, Ordering::Release);
              self.wake_owner();
              return Ok(());
            }
          }
        }
      }
      return self.keep(inner, &source, (description.Width, description.Height), source_time_ns, arrival_time_ns);
    }
    // NOTICE: a changed content size ends the stream instead of recreating the pool. Measured on
    // Windows 11 (`background-session-eval geometry`): a window whose DWM frame bounds first
    // covered its whole rectangle and, after a move, only its visible frame kept arriving from the
    // old origin after `Recreate` (the visible left edge at x = 7, the right edge cut off), while a
    // capture session opened at that moment lined up. Frames that do not line up with the window's
    // frame send every point read off them to the wrong place, so the owner opens a new stream.
    // Removal condition: `Recreate` keeping frames aligned with the window's current frame bounds
    // on the supported Windows builds. A resident stream follows the same rule only when the
    // border changed (above).
    if content.Width > 0 && content.Height > 0 && (content.Width != inner.size.Width || content.Height != inner.size.Height) {
      drop(inner);
      self.resized.store(true, Ordering::Release);
      self.first_frame.notify_all();
      return Ok(());
    }
    self.keep(inner, &source, (description.Width, description.Height), source_time_ns, arrival_time_ns)
  }

  /// Copies `source` into the stream's pool and makes it the newest frame.
  fn keep(
    &self,
    mut inner: MutexGuard<'_, Inner>,
    source: &ID3D11Texture2D,
    size: (u32, u32),
    source_time_ns: Option<i64>,
    arrival_time_ns: i64,
  ) -> Result<(), String> {
    let texture = self.pool.copy(source, size)?;
    // Replacing the previous newest frame returns its texture to the pool unless a read still
    // holds it.
    inner.newest = Some(StoredFrame {
      texture: Arc::new(texture),
      source_time_ns,
      arrival_time_ns,
    });
    inner.recreated_at = None;
    self.frames.fetch_add(1, Ordering::Release);
    drop(inner);
    self.wake_owner();
    Ok(())
  }
}

impl FrameStream {
  /// Starts observing `hwnd`. The window must have a size: a minimized window has none.
  pub fn open(hwnd: HWND) -> DriverResult<Self> {
    let d3d = get_or_init_d3d_context()?;
    let item = item_for_window(hwnd)?;
    Self::open_item(d3d, &item)
  }

  /// Starts a resident capture stream of `hwnd`: it follows resizes in place where that keeps
  /// frames aligned, asks WGC for updates at up to twice `max_fps`, includes the window's menus
  /// and popups where the OS supports it, and notifies `wake` on every stored frame and state
  /// change. Its owner takes frames with [`Self::newest_after`].
  pub(crate) fn open_resident(hwnd: HWND, max_fps: u32, wake: Arc<Wake>) -> DriverResult<Self> {
    let d3d = get_or_init_d3d_context()?;
    let item = item_for_window(hwnd)?;
    let raw = hwnd.0 as isize;
    let follow = Follow {
      hwnd: raw,
      opened_border: crate::window::invisible_border_of(raw),
      wake,
    };
    Self::open_with(d3d, &item, SessionSettings::resident(max_fps), Some(follow))
  }

  /// Shares pool draining and GPU/CPU staging with on-demand window and display capture.
  /// The context is resolved before taking the on-demand cache lock, preserving reset lock order.
  pub(super) fn open_item(d3d: Arc<D3dContext>, item: &GraphicsCaptureItem) -> DriverResult<Self> {
    Self::open_with(d3d, item, SessionSettings::on_demand(), None)
  }

  fn open_with(d3d: Arc<D3dContext>, item: &GraphicsCaptureItem, settings: SessionSettings, follow: Option<Follow>) -> DriverResult<Self> {
    let size = item.Size().map_err(|error| backend(format!("failed to read the capture item size: {error}")))?;
    if size.Width <= 0 || size.Height <= 0 {
      return Err(invalid_input(format!("target has zero or invalid dimensions ({}x{}); target may be minimized", size.Width, size.Height)));
    }
    let frame_pool =
      Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt_device, DirectXPixelFormat::B8G8R8A8UIntNormalized, BUFFERS, size)
        .map_err(|error| backend(format!("failed to create the frame pool: {error}")))?;
    let shared = Arc::new(Shared {
      pool: TexturePool::new(d3d),
      frames: AtomicU64::new(0),
      closed: AtomicBool::new(false),
      resized: AtomicBool::new(false),
      recreates: AtomicU64::new(0),
      failure: Mutex::new(None),
      inner: Mutex::new(Inner {
        size,
        newest: None,
        delivered: 0,
        recreated_at: None,
      }),
      first_frame: Condvar::new(),
      follow,
    });

    let arrived = shared.clone();
    // NOTICE: the registration token is not kept. The handler stays registered until the pool is
    // closed, which `Drop` does.
    frame_pool
      .FrameArrived(&TypedEventHandler::new(move |pool: &Option<Direct3D11CaptureFramePool>, _| {
        if let Some(pool) = pool {
          arrived.on_frame_arrived(pool);
        }
        Ok(())
      }))
      .map_err(|error| backend(format!("failed to register the FrameArrived handler: {error}")))?;
    let closing = shared.clone();
    item
      .Closed(&TypedEventHandler::new(move |_, _| {
        closing.closed.store(true, Ordering::Release);
        closing.wake_owner();
        Ok(())
      }))
      .map_err(|error| backend(format!("failed to register the Closed handler: {error}")))?;

    let session =
      frame_pool.CreateCaptureSession(item).map_err(|error| backend(format!("failed to create the capture session: {error}")))?;
    // NOTICE: every setter below is feature-detected by trying it. windows-rs casts the session to
    // the WinRT interface that carries the property, and a build without that interface fails the
    // call; the session then keeps the OS default. The border and cursor setters exist from
    // Windows 10 2104 and Windows 11; an older build keeps the border and the cursor, which only
    // changes what the user sees around the window.
    let _ = session.SetIsBorderRequired(settings.border_required);
    let _ = session.SetIsCursorCaptureEnabled(settings.cursor_capture);
    // On-demand captures and background sessions leave the update interval and secondary windows
    // at the OS default (`SessionSettings::on_demand`), so their frames are as before.
    if let Some(interval) = settings.min_update_interval_hns {
      // NOTICE: `MinUpdateInterval` is only on newer Windows 11 builds. Without it WGC updates
      // at about 60 per second, so a stream asking for more gets at most that.
      let _ = session.SetMinUpdateInterval(TimeSpan { Duration: interval });
    }
    if settings.include_secondary_windows {
      // NOTICE: `IncludeSecondaryWindows` is only on newer Windows 11 builds. Without it a
      // window's menus and popups, which are separate top-level windows, are not in its frames.
      let _ = session.SetIncludeSecondaryWindows(true);
    }
    session.StartCapture().map_err(|error| backend(format!("failed to start the capture session: {error}")))?;
    Ok(Self {
      shared,
      frame_pool,
      session,
    })
  }

  /// Frames the compositor has delivered so far. Constant while the window does not change.
  pub fn frames_delivered(&self) -> u64 {
    self.shared.frames.load(Ordering::Acquire)
  }

  /// Frame pools recreated in place after a size change; always 0 outside a resident stream.
  pub(crate) fn recreates(&self) -> u64 {
    self.shared.recreates.load(Ordering::Relaxed)
  }

  /// When the pool was recreated, if no frame at the new size has been stored since.
  ///
  /// NOTICE: the frame that triggers `Recreate` is dropped, and so are frames rendered before it
  /// (`frame_fit` returns `Stale`). A window that painted its new size before the recreate and
  /// then stays still makes the compositor send nothing more, so the stream would hold no frame
  /// at the new size. Measured live on Windows 11 (`a_resident_stream_follows_a_resize_in_place`,
  /// 4 of 4 runs). The owner reopens the session when this stays set: a new session always
  /// delivers a first frame.
  pub(crate) fn unanswered_recreate(&self) -> Option<Instant> {
    lock(&self.shared.inner).recreated_at
  }

  /// Whether the stream can still deliver frames, and why not.
  pub(crate) fn state(&self) -> Result<(), StreamError> {
    self.check()
  }

  /// The newest stored frame if it is newer than frame number `seen`. Never waits and never
  /// copies to the CPU; the frame's texture stays out of the pool until its pixels drop.
  pub(crate) fn newest_after(&self, seen: u64) -> Option<NewestFrame> {
    let inner = lock(&self.shared.inner);
    let number = self.shared.frames.load(Ordering::Acquire);
    if number <= seen {
      return None;
    }
    let newest = inner.newest.clone()?;
    drop(inner);
    Some(NewestFrame {
      number,
      pixel_size: newest.texture.size,
      source_time_ns: newest.source_time_ns,
      arrival_time_ns: newest.arrival_time_ns,
      pixels: Arc::new(WgcFramePixels {
        frame: newest.texture,
        pool: Arc::clone(&self.shared.pool),
      }),
    })
  }

  fn check(&self) -> Result<(), StreamError> {
    if let Some(message) = lock(&self.shared.failure).clone() {
      return Err(StreamError::Failed(message));
    }
    if self.shared.closed.load(Ordering::Acquire) {
      return Err(StreamError::Closed);
    }
    if self.shared.resized.load(Ordering::Acquire) {
      return Err(StreamError::Resized);
    }
    Ok(())
  }

  /// Reads the newest frame if it is newer than the one the previous read returned. The very
  /// first read waits up to `first_frame_wait` for the compositor's first frame; later reads
  /// never wait.
  pub fn read(&self, first_frame_wait: Duration) -> Result<FrameUpdate, StreamError> {
    let deadline = Instant::now() + first_frame_wait;
    let mut inner = lock(&self.shared.inner);
    loop {
      self.check()?;
      if self.shared.frames.load(Ordering::Acquire) > 0 {
        break;
      }
      let now = Instant::now();
      if now >= deadline {
        return Err(StreamError::NoFrame);
      }
      inner = self.shared.first_frame.wait_timeout(inner, deadline - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
    }
    self.check()?;
    let number = self.shared.frames.load(Ordering::Acquire);
    if number == inner.delivered {
      return Ok(FrameUpdate::Unchanged {
        frame_number: number,
      });
    }

    let newest = inner.newest.clone().ok_or(StreamError::NoFrame)?;
    // The read holds its own reference to the frame, so arriving frames are stored meanwhile.
    drop(inner);
    let image = self.shared.pool.read_rgba(&newest.texture).map_err(StreamError::Failed)?;
    // Only a successful read counts as delivered, so a failed one is retried by the next read.
    let mut inner = lock(&self.shared.inner);
    inner.delivered = inner.delivered.max(number);
    drop(inner);
    Ok(FrameUpdate::Fresh {
      image,
      frame_number: number,
      source_time_ns: newest.source_time_ns,
      arrival_time_ns: newest.arrival_time_ns,
    })
  }
}

impl Drop for FrameStream {
  fn drop(&mut self) {
    let _ = self.session.Close();
    let _ = self.frame_pool.Close();
  }
}
