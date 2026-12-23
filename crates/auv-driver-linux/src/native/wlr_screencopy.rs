//! 基于 `zwlr_screencopy_manager_v1` 的免授权多屏截图后端。
//!
//! 在 niri、Sway、Hyprland 等支持该协议的 Wayland 合成器上，无需弹出
//! ScreenCast 授权窗口即可按需抓取任意输出并还原旋转/翻转方向。
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::Rect;
use wayland_client::{
  Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
  globals::{GlobalListContents, registry_queue_init},
  protocol::{
    wl_buffer::WlBuffer,
    wl_output::{self, Transform, WlOutput},
    wl_registry,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
  },
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
  zxdg_output_manager_v1::ZxdgOutputManagerV1,
  zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
  zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
  zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::error::{backend, not_found};

const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

struct OutputInfo {
  wl_output: WlOutput,
  name: Option<String>,
  transform: Transform,
  logical_position: Option<(i32, i32)>,
  logical_size: Option<(i32, i32)>,
}

impl OutputInfo {
  fn logical_rect(&self) -> Option<Rect> {
    let (x, y) = self.logical_position?;
    let (width, height) = self.logical_size?;
    if width <= 0 || height <= 0 {
      return None;
    }
    Some(Rect::new(f64::from(x), f64::from(y), f64::from(width), f64::from(height)))
  }
}

struct ShmBuffer {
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
  fn allocate(shm: &WlShm, format: wl_shm::Format, width: u32, height: u32, stride: u32, qh: &QueueHandle<State>) -> DriverResult<Self> {
    if width == 0 || height == 0 || stride == 0 {
      return Err(backend("wlr-screencopy returned invalid buffer dimensions"));
    }
    if u64::from(stride) < u64::from(width) * 4 {
      return Err(backend(format!("wlr-screencopy stride {stride} is narrower than row width {}", u64::from(width) * 4)));
    }
    let length = usize::try_from(u64::from(stride) * u64::from(height)).map_err(|_| backend("wlr-screencopy buffer size overflows"))?;
    // SAFETY: 传入有效的 NUL 结尾 C 字符串与标准 CLOEXEC 标志。
    let raw_fd = unsafe { libc::memfd_create(c"auv-wlr-screencopy".as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
      return Err(backend(format!("create screencopy memfd: {}", std::io::Error::last_os_error())));
    }
    // SAFETY: `raw_fd` 是刚创建且归当前作用域独占的描述符。
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    // SAFETY: `fd` 有效且 `length` 为正。
    if unsafe { libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) } < 0 {
      return Err(backend(format!("resize screencopy memfd: {}", std::io::Error::last_os_error())));
    }
    let pool_len = i32::try_from(length).map_err(|_| backend("wlr-screencopy buffer exceeds i32 pool size"))?;
    let pool = shm.create_pool(fd.as_fd(), pool_len, qh, ());
    let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, format, qh, ());
    // SAFETY: 映射范围与刚调整好大小的独占 memfd 一致，并在 Drop 中解除映射。
    let map = unsafe { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
    if map == libc::MAP_FAILED {
      buffer.destroy();
      pool.destroy();
      return Err(backend(format!("mmap screencopy memfd: {}", std::io::Error::last_os_error())));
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

  fn bytes(&self) -> &[u8] {
    // SAFETY: 仅在合成器发送 Ready 后读取，且映射生命周期与 `self` 绑定。
    unsafe { std::slice::from_raw_parts(self.map, self.length) }
  }
}

impl Drop for ShmBuffer {
  fn drop(&mut self) {
    // wayland-client 丢弃代理对象不会发送 destroy，需先销毁 buffer 再销毁 pool。
    self.buffer.destroy();
    self.pool.destroy();
    // SAFETY: `self.map` 由 `allocate` 映射，长度固定为 `self.length`。
    unsafe {
      libc::munmap(self.map.cast(), self.length);
    }
  }
}

struct State {
  outputs: Vec<OutputInfo>,
  shm: Option<WlShm>,
  frame: Option<ZwlrScreencopyFrameV1>,
  wait_buffer_done: bool,
  wanted: Option<(wl_shm::Format, u32, u32, u32)>,
  buffer: Option<ShmBuffer>,
  y_invert: bool,
  ready: bool,
  failed: bool,
  error: Option<String>,
}

impl State {
  fn new(wait_buffer_done: bool) -> Self {
    Self {
      outputs: Vec::new(),
      shm: None,
      frame: None,
      wait_buffer_done,
      wanted: None,
      buffer: None,
      y_invert: false,
      ready: false,
      failed: false,
      error: None,
    }
  }

  fn submit_copy(&mut self, qh: &QueueHandle<Self>) {
    let Some((format, width, height, stride)) = self.wanted else {
      self.error = Some("wlr-screencopy frame did not advertise a shm buffer".into());
      return;
    };
    let Some(shm) = self.shm.as_ref() else {
      self.error = Some("wl_shm is unavailable".into());
      return;
    };
    let buffer = match ShmBuffer::allocate(shm, format, width, height, stride, qh) {
      Ok(buffer) => buffer,
      Err(error) => {
        self.error = Some(error.to_string());
        return;
      }
    };
    if let Some(frame) = self.frame.as_ref() {
      frame.copy(&buffer.buffer);
    }
    self.buffer = Some(buffer);
  }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
  fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {
  }
}
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore ZxdgOutputManagerV1);
delegate_noop!(State: ignore ZwlrScreencopyManagerV1);

impl Dispatch<WlOutput, usize> for State {
  fn event(state: &mut Self, _: &WlOutput, event: wl_output::Event, index: &usize, _: &Connection, _: &QueueHandle<Self>) {
    let Some(output) = state.outputs.get_mut(*index) else {
      return;
    };
    match event {
      wl_output::Event::Name { name } => output.name = Some(name),
      wl_output::Event::Geometry { transform, .. } => {
        if let Ok(transform) = transform.into_result() {
          output.transform = transform;
        }
      }
      _ => {}
    }
  }
}

impl Dispatch<ZxdgOutputV1, usize> for State {
  fn event(state: &mut Self, _: &ZxdgOutputV1, event: zxdg_output_v1::Event, index: &usize, _: &Connection, _: &QueueHandle<Self>) {
    let Some(output) = state.outputs.get_mut(*index) else {
      return;
    };
    match event {
      zxdg_output_v1::Event::LogicalPosition { x, y } => output.logical_position = Some((x, y)),
      zxdg_output_v1::Event::LogicalSize { width, height } => output.logical_size = Some((width, height)),
      zxdg_output_v1::Event::Name { name } => {
        output.name.get_or_insert(name);
      }
      _ => {}
    }
  }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
  fn event(
    state: &mut Self,
    _: &ZwlrScreencopyFrameV1,
    event: zwlr_screencopy_frame_v1::Event,
    _: &(),
    _: &Connection,
    qh: &QueueHandle<Self>,
  ) {
    match event {
      zwlr_screencopy_frame_v1::Event::Buffer {
        format,
        width,
        height,
        stride,
      } => {
        match format.into_result() {
          Ok(format @ (wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 | wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888)) => {
            state.wanted = Some((format, width, height, stride));
            if !state.wait_buffer_done {
              state.submit_copy(qh);
            }
          }
          Ok(other) => {
            // v3 合成器可能先报非 32 位格式再报兼容格式；仅记录而不立即覆盖已有可用格式。
            if state.wanted.is_none() {
              state.error = Some(format!("unsupported wlr-screencopy shm format {other:?}"));
            }
          }
          Err(_) => {
            if state.wanted.is_none() {
              state.error = Some("wlr-screencopy advertised an unknown shm format".into());
            }
          }
        }
      }
      zwlr_screencopy_frame_v1::Event::BufferDone => {
        if state.wait_buffer_done && state.buffer.is_none() {
          // 找到可用格式后清掉之前因跳过不兼容格式留下的错误。
          if state.wanted.is_some() {
            state.error = None;
          }
          state.submit_copy(qh);
        }
      }
      zwlr_screencopy_frame_v1::Event::Flags { flags } => {
        state.y_invert = flags.into_result().is_ok_and(|flags| flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert));
      }
      zwlr_screencopy_frame_v1::Event::Ready { .. } => state.ready = true,
      zwlr_screencopy_frame_v1::Event::Failed => state.failed = true,
      _ => {}
    }
  }
}

/// 快速校验当前合成器是否具备 `zwlr_screencopy_manager_v1`、`wl_shm` 与可用输出。
pub fn probe_available() -> DriverResult<()> {
  let connection = Connection::connect_to_env().map_err(|error| backend(format!("connect to Wayland compositor: {error}")))?;
  let (globals, _queue) =
    registry_queue_init::<State>(&connection).map_err(|error| backend(format!("initialize Wayland registry: {error}")))?;
  let list = globals.contents().clone_list();
  if !list.iter().any(|global| global.interface == "zwlr_screencopy_manager_v1") {
    return Err(backend("compositor does not advertise zwlr_screencopy_manager_v1"));
  }
  if !list.iter().any(|global| global.interface == "wl_shm") {
    return Err(backend("compositor does not advertise wl_shm"));
  }
  if !list.iter().any(|global| global.interface == "wl_output") {
    return Err(backend("compositor advertised no Wayland outputs"));
  }
  Ok(())
}

/// 通过 `zwlr_screencopy_v1` 截取指定输出，不弹出授权对话框。
pub fn capture_output(display_id: Option<&str>, target_bounds: Option<Rect>) -> DriverResult<image::RgbaImage> {
  let connection = Connection::connect_to_env().map_err(|error| backend(format!("connect to Wayland compositor: {error}")))?;
  let (globals, mut queue) =
    registry_queue_init::<State>(&connection).map_err(|error| backend(format!("initialize Wayland registry: {error}")))?;
  let qh = queue.handle();
  let manager: ZwlrScreencopyManagerV1 =
    globals.bind(&qh, 1..=3, ()).map_err(|error| backend(format!("bind zwlr_screencopy_manager_v1: {error}")))?;
  let shm: WlShm = globals.bind(&qh, 1..=1, ()).map_err(|error| backend(format!("bind wl_shm: {error}")))?;
  let output_manager: ZxdgOutputManagerV1 =
    globals.bind(&qh, 1..=3, ()).map_err(|error| backend(format!("bind zxdg_output_manager_v1: {error}")))?;

  // v3 在列出全部格式后才发 BufferDone；v1/v2 直接在 Buffer 事件里发 copy。
  let mut state = State::new(manager.version() >= 3);
  state.shm = Some(shm);
  for (index, global) in globals.contents().clone_list().into_iter().filter(|global| global.interface == "wl_output").enumerate() {
    state.outputs.push(OutputInfo {
      wl_output: globals.registry().bind::<WlOutput, _, _>(global.name, global.version.min(4), &qh, index),
      name: None,
      transform: Transform::Normal,
      logical_position: None,
      logical_size: None,
    });
  }
  if state.outputs.is_empty() {
    return Err(not_found("Wayland output"));
  }
  let xdg_outputs: Vec<_> =
    state.outputs.iter().enumerate().map(|(index, output)| output_manager.get_xdg_output(&output.wl_output, &qh, index)).collect();
  queue.roundtrip(&mut state).map_err(|error| backend(format!("read Wayland output geometry: {error}")))?;
  for xdg_output in xdg_outputs {
    xdg_output.destroy();
  }

  let candidates: Vec<(Option<&str>, Option<Rect>)> =
    state.outputs.iter().map(|output| (output.name.as_deref(), output.logical_rect())).collect();
  let selected = select_output_index(&candidates, display_id, target_bounds)?;
  let transform = state.outputs[selected].transform;
  // overlay_cursor = 0 隐藏光标，与 ScreenCast 会话的 CursorMode::Hidden 保持一致。
  let frame = manager.capture_output(0, &state.outputs[selected].wl_output, &qh, ());
  state.frame = Some(frame);
  connection.flush().map_err(|error| backend(format!("flush wlr-screencopy request: {error}")))?;

  let deadline = Instant::now() + FRAME_TIMEOUT;
  while !state.ready && !state.failed && state.error.is_none() {
    queue.dispatch_pending(&mut state).map_err(|error| backend(format!("dispatch wlr-screencopy events: {error}")))?;
    // BufferDone 回调里提交的 frame.copy 需立即 flush，否则合成器永远收不到拷贝请求。
    connection.flush().map_err(|error| backend(format!("flush wlr-screencopy request: {error}")))?;
    if state.ready || state.failed || state.error.is_some() {
      break;
    }
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
      return Err(backend("wlr-screencopy timed out waiting for frame"));
    };
    let Some(guard) = queue.prepare_read() else {
      continue;
    };
    let fd = guard.connection_fd().as_raw_fd();
    let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as i32;
    let mut pollfd = libc::pollfd {
      fd,
      events: libc::POLLIN,
      revents: 0,
    };
    // SAFETY: `pollfd` 指向单个有效的栈变量。
    let polled = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
    if polled < 0 {
      drop(guard);
      let error = std::io::Error::last_os_error();
      if error.kind() == std::io::ErrorKind::Interrupted {
        continue;
      }
      return Err(backend(format!("poll Wayland display for wlr-screencopy: {error}")));
    }
    if polled == 0 {
      drop(guard);
      return Err(backend("wlr-screencopy timed out waiting for frame"));
    }
    guard.read().map_err(|error| backend(format!("read wlr-screencopy events: {error}")))?;
    queue.dispatch_pending(&mut state).map_err(|error| backend(format!("dispatch wlr-screencopy events: {error}")))?;
  }

  let result = if let Some(error) = state.error.take() {
    Err(backend(error))
  } else if state.failed {
    Err(backend("compositor failed wlr-screencopy capture"))
  } else {
    let buffer = state.buffer.as_ref().ok_or_else(|| backend("wlr-screencopy finished without buffer"))?;
    decode_shm_to_rgba(buffer.bytes(), buffer.format, buffer.width, buffer.height, buffer.stride, state.y_invert, transform)
  };
  if let Some(frame) = state.frame.take() {
    frame.destroy();
  }
  let _ = connection.flush();
  result
}

fn select_output_index(
  outputs: &[(Option<&str>, Option<Rect>)],
  display_id: Option<&str>,
  target_bounds: Option<Rect>,
) -> DriverResult<usize> {
  if outputs.is_empty() {
    return Err(not_found("Wayland output"));
  }
  if let Some(id) = display_id
    && let Some(index) = outputs.iter().position(|(name, _)| *name == Some(id))
  {
    return Ok(index);
  }
  if let Some(bounds) = target_bounds
    && let Some(index) = outputs.iter().position(|(_, rect)| *rect == Some(bounds))
  {
    return Ok(index);
  }
  if display_id.is_some() || target_bounds.is_some() {
    return Err(not_found(format!("Wayland output matching id={display_id:?} bounds={target_bounds:?}")));
  }
  Ok(0)
}

fn invert_transform(transform: Transform) -> Transform {
  match transform {
    Transform::Normal => Transform::Flipped180,
    Transform::_90 => Transform::Flipped270,
    Transform::_180 => Transform::Flipped,
    Transform::_270 => Transform::Flipped90,
    Transform::Flipped => Transform::_180,
    Transform::Flipped90 => Transform::_270,
    Transform::Flipped180 => Transform::Normal,
    Transform::Flipped270 => Transform::_90,
    other => other,
  }
}

fn decode_shm_to_rgba(
  raw: &[u8],
  format: wl_shm::Format,
  width: u32,
  height: u32,
  stride: u32,
  y_invert: bool,
  transform: Transform,
) -> DriverResult<image::RgbaImage> {
  let row_bytes = width.checked_mul(4).ok_or_else(|| backend("wlr-screencopy row overflows"))? as usize;
  let stride = stride as usize;
  if stride < row_bytes {
    return Err(backend("wlr-screencopy stride is narrower than row width"));
  }
  let required = stride.checked_mul(height as usize).ok_or_else(|| backend("wlr-screencopy buffer size overflows"))?;
  if raw.len() < required {
    return Err(backend("wlr-screencopy buffer is shorter than expected"));
  }

  let effective = if y_invert {
    invert_transform(transform)
  } else {
    transform
  };
  let turned = matches!(effective, Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270);
  let (out_width, out_height) = if turned {
    (height, width)
  } else {
    (width, height)
  };
  let mut out = vec![0u8; out_width as usize * out_height as usize * 4];
  let (last_x, last_y) = (width as i32 - 1, height as i32 - 1);

  for y in 0..out_height as i32 {
    for x in 0..out_width as i32 {
      let (src_x, src_y) = match effective {
        Transform::_90 => (y, last_y - x),
        Transform::_180 => (last_x - x, last_y - y),
        Transform::_270 => (last_x - y, x),
        Transform::Flipped => (last_x - x, y),
        Transform::Flipped90 => (y, x),
        Transform::Flipped180 => (x, last_y - y),
        Transform::Flipped270 => (last_x - y, last_y - x),
        _ => (x, y),
      };
      let from = src_y as usize * stride + src_x as usize * 4;
      let to = (y as usize * out_width as usize + x as usize) * 4;
      let pixel = &raw[from..from + 4];
      out[to..to + 4].copy_from_slice(&match format {
        wl_shm::Format::Argb8888 => [pixel[2], pixel[1], pixel[0], pixel[3]],
        wl_shm::Format::Xrgb8888 => [pixel[2], pixel[1], pixel[0], 255],
        wl_shm::Format::Abgr8888 => [pixel[0], pixel[1], pixel[2], pixel[3]],
        wl_shm::Format::Xbgr8888 => [pixel[0], pixel[1], pixel[2], 255],
        other => return Err(backend(format!("unsupported wlr-screencopy shm format {other:?}"))),
      });
    }
  }

  image::RgbaImage::from_raw(out_width, out_height, out).ok_or_else(|| backend("failed to build RGBA image from wlr-screencopy buffer"))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn padded_pixels(width: u32, height: u32, stride_extra: usize) -> (Vec<u8>, u32) {
    let stride = width as usize * 4 + stride_extra;
    let mut raw = vec![0xEE; stride * height as usize];
    for y in 0..height {
      for x in 0..width {
        let index = (y * width + x + 1) as u8;
        let offset = y as usize * stride + x as usize * 4;
        // 像素字节按 [0, 1, 2, 3] = [index, index+10, index+20, index+30]
        raw[offset..offset + 4].copy_from_slice(&[index, index + 10, index + 20, index + 30]);
      }
    }
    (raw, stride as u32)
  }

  #[test]
  fn decodes_all_supported_shm_formats_with_stride_padding() {
    let (raw, stride) = padded_pixels(2, 1, 8);
    let argb = decode_shm_to_rgba(&raw, wl_shm::Format::Argb8888, 2, 1, stride, false, Transform::Normal).unwrap();
    assert_eq!(argb.get_pixel(0, 0).0, [21, 11, 1, 31]);
    assert_eq!(argb.get_pixel(1, 0).0, [22, 12, 2, 32]);

    let xrgb = decode_shm_to_rgba(&raw, wl_shm::Format::Xrgb8888, 2, 1, stride, false, Transform::Normal).unwrap();
    assert_eq!(xrgb.get_pixel(0, 0).0, [21, 11, 1, 255]);

    let abgr = decode_shm_to_rgba(&raw, wl_shm::Format::Abgr8888, 2, 1, stride, false, Transform::Normal).unwrap();
    assert_eq!(abgr.get_pixel(0, 0).0, [1, 11, 21, 31]);

    let xbgr = decode_shm_to_rgba(&raw, wl_shm::Format::Xbgr8888, 2, 1, stride, false, Transform::Normal).unwrap();
    assert_eq!(xbgr.get_pixel(0, 0).0, [1, 11, 21, 255]);
  }

  #[test]
  fn decodes_y_invert_and_all_transforms() {
    let (raw, stride) = padded_pixels(3, 2, 0);
    let normal_inverted = decode_shm_to_rgba(&raw, wl_shm::Format::Abgr8888, 3, 2, stride, true, Transform::Normal).unwrap();
    assert_eq!(normal_inverted.dimensions(), (3, 2));
    // 原 (0, 1) 是像素 4，翻转后应在 (0, 0)。
    assert_eq!(normal_inverted.get_pixel(0, 0).0[0], 4);
    assert_eq!(normal_inverted.get_pixel(0, 1).0[0], 1);

    let rotated = decode_shm_to_rgba(&raw, wl_shm::Format::Abgr8888, 3, 2, stride, false, Transform::_90).unwrap();
    assert_eq!(rotated.dimensions(), (2, 3));
    assert_eq!(rotated.get_pixel(0, 0).0[0], 4);
    assert_eq!(rotated.get_pixel(1, 0).0[0], 1);

    for transform in [
      Transform::Normal,
      Transform::_90,
      Transform::_180,
      Transform::_270,
      Transform::Flipped,
      Transform::Flipped90,
      Transform::Flipped180,
      Transform::Flipped270,
    ] {
      let image = decode_shm_to_rgba(&raw, wl_shm::Format::Abgr8888, 3, 2, stride, false, transform).unwrap();
      let turned = matches!(transform, Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270);
      assert_eq!(image.dimensions(), if turned { (2, 3) } else { (3, 2) });
      let mut values: Vec<u8> = image.pixels().map(|pixel| pixel.0[0]).collect();
      values.sort_unstable();
      assert_eq!(values, vec![1, 2, 3, 4, 5, 6]);
    }
  }

  #[test]
  fn selects_output_by_name_or_bounds() {
    let outputs = [
      (Some("DP-3"), Some(Rect::new(0.0, 0.0, 1000.0, 1600.0))),
      (Some("DP-1"), Some(Rect::new(1000.0, 0.0, 3792.0, 1600.0))),
    ];
    assert_eq!(select_output_index(&outputs, Some("DP-1"), None).unwrap(), 1);
    assert_eq!(select_output_index(&outputs, None, Some(Rect::new(0.0, 0.0, 1000.0, 1600.0))).unwrap(), 0);
    assert_eq!(select_output_index(&outputs, None, None).unwrap(), 0);
    assert!(select_output_index(&outputs, Some("HDMI-1"), None).is_err());
  }
}
