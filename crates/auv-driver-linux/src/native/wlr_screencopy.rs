//! Unprompted multi-monitor capture backend based on `zwlr_screencopy_manager_v1`.
//!
//! On Wayland compositors such as niri, Sway, and Hyprland that expose this protocol,
//! any output can be captured on demand with orientation restored without a ScreenCast dialog.
use std::os::fd::AsRawFd;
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

use super::shm_buffer::ShmBuffer;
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

struct State {
  outputs: Vec<OutputInfo>,
  shm: Option<WlShm>,
  frame: Option<ZwlrScreencopyFrameV1>,
  wait_buffer_done: bool,
  wanted: Option<(wl_shm::Format, u32, u32, u32)>,
  unsupported_format_error: Option<String>,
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
      unsupported_format_error: None,
      buffer: None,
      y_invert: false,
      ready: false,
      failed: false,
      error: None,
    }
  }

  fn submit_copy(&mut self, qh: &QueueHandle<Self>) {
    if self.buffer.is_some() {
      return;
    }
    let Some((format, width, height, stride)) = self.wanted else {
      self.error =
        Some(self.unsupported_format_error.take().unwrap_or_else(|| "wlr-screencopy frame did not advertise a shm buffer".into()));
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
      frame.copy(buffer.wl_buffer());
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
        if state.buffer.is_some() || state.error.is_some() {
          return;
        }
        match format.into_result() {
          Ok(format @ (wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 | wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888)) => {
            state.wanted = Some((format, width, height, stride));
            state.unsupported_format_error = None;
            if !state.wait_buffer_done {
              state.submit_copy(qh);
            }
          }
          Ok(other) => {
            let message = format!("unsupported wlr-screencopy shm format {other:?}");
            if state.wait_buffer_done {
              // v3 compositors may emit non-32-bit formats before compatible ones; defer failure until BufferDone.
              if state.wanted.is_none() {
                state.unsupported_format_error = Some(message);
              }
            } else if state.wanted.is_none() {
              state.error = Some(message);
            }
          }
          Err(_) => {
            let message = "wlr-screencopy advertised an unknown shm format".to_string();
            if state.wait_buffer_done {
              if state.wanted.is_none() {
                state.unsupported_format_error = Some(message);
              }
            } else if state.wanted.is_none() {
              state.error = Some(message);
            }
          }
        }
      }
      zwlr_screencopy_frame_v1::Event::BufferDone => {
        if state.wait_buffer_done && state.buffer.is_none() && state.error.is_none() {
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

/// Quickly checks whether the compositor exposes `zwlr_screencopy_manager_v1`, `wl_shm`,
/// `zxdg_output_manager_v1`, and outputs.
pub fn probe_available() -> DriverResult<()> {
  let connection = Connection::connect_to_env().map_err(|error| backend(format!("connect to Wayland compositor: {error}")))?;
  probe_available_on(&connection)
}

fn probe_available_on(connection: &Connection) -> DriverResult<()> {
  let (globals, _queue) =
    registry_queue_init::<State>(connection).map_err(|error| backend(format!("initialize Wayland registry: {error}")))?;
  let list = globals.contents().clone_list();
  if !list.iter().any(|global| global.interface == "zwlr_screencopy_manager_v1") {
    return Err(backend("compositor does not advertise zwlr_screencopy_manager_v1"));
  }
  if !list.iter().any(|global| global.interface == "wl_shm") {
    return Err(backend("compositor does not advertise wl_shm"));
  }
  if !list.iter().any(|global| global.interface == "zxdg_output_manager_v1") {
    return Err(backend("compositor does not advertise zxdg_output_manager_v1"));
  }
  if !list.iter().any(|global| global.interface == "wl_output") {
    return Err(backend("compositor advertised no Wayland outputs"));
  }
  Ok(())
}

/// Captures the target output via `zwlr_screencopy_v1` without prompting for consent.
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

  // v3 sends BufferDone after listing all formats; v1/v2 copy directly from the Buffer event.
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
  // overlay_cursor = 0 hides the cursor, matching ScreenCast's CursorMode::Hidden.
  let frame = manager.capture_output(0, &state.outputs[selected].wl_output, &qh, ());
  state.frame = Some(frame);
  connection.flush().map_err(|error| backend(format!("flush wlr-screencopy request: {error}")))?;

  let deadline = Instant::now() + FRAME_TIMEOUT;
  while !state.ready && !state.failed && state.error.is_none() {
    queue.dispatch_pending(&mut state).map_err(|error| backend(format!("dispatch wlr-screencopy events: {error}")))?;
    // Flush immediately so frame.copy queued inside BufferDone reaches the compositor.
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
    // SAFETY: `pollfd` points to a single valid stack variable.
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
    decode_shm_to_rgba(buffer.bytes(), buffer.format(), buffer.width(), buffer.height(), buffer.stride(), state.y_invert, transform)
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

  let turned = matches!(transform, Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270);
  let (out_width, out_height) = if turned {
    (height, width)
  } else {
    (width, height)
  };
  let mut out = vec![0u8; out_width as usize * out_height as usize * 4];
  let (last_x, last_y) = (width as i32 - 1, height as i32 - 1);

  for y in 0..out_height as i32 {
    for x in 0..out_width as i32 {
      let (src_x, mut src_y) = match transform {
        Transform::_90 => (y, last_y - x),
        Transform::_180 => (last_x - x, last_y - y),
        Transform::_270 => (last_x - y, x),
        Transform::Flipped => (last_x - x, y),
        Transform::Flipped90 => (y, x),
        Transform::Flipped180 => (x, last_y - y),
        Transform::Flipped270 => (last_x - y, last_y - x),
        _ => (x, y),
      };
      // YInvert flips rows in raw shm buffer coordinates before the output transform is undone.
      if y_invert {
        src_y = last_y - src_y;
      }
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
        // Pixel bytes are [0, 1, 2, 3] = [index, index+10, index+20, index+30].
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
    // Pixel 4 starts at (0, 1) and lands at (0, 0) after vertical flip.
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

  #[test]
  fn decodes_y_invert_before_output_transform_for_all_transforms() {
    let (raw, stride) = padded_pixels(3, 2, 4);
    let stride_usize = stride as usize;
    let mut y_inverted = vec![0u8; raw.len()];
    for y in 0..2usize {
      let src_row = (1 - y) * stride_usize;
      let dst_row = y * stride_usize;
      y_inverted[dst_row..dst_row + stride_usize].copy_from_slice(&raw[src_row..src_row + stride_usize]);
    }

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
      let expected = decode_shm_to_rgba(&raw, wl_shm::Format::Abgr8888, 3, 2, stride, false, transform).unwrap();
      let actual = decode_shm_to_rgba(&y_inverted, wl_shm::Format::Abgr8888, 3, 2, stride, true, transform).unwrap();
      assert_eq!(actual.as_raw(), expected.as_raw(), "y_invert mismatch for {transform:?}");
    }
  }

  fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_ne_bytes());
  }

  fn wl_message(object_id: u32, opcode: u16, payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    push_u32(&mut out, object_id);
    push_u32(&mut out, (size << 16) | u32::from(opcode));
    out.extend_from_slice(payload);
    out
  }

  fn wl_global_event(registry_id: u32, name: u32, interface: &str, version: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    push_u32(&mut payload, name);
    let str_len = (interface.len() + 1) as u32;
    push_u32(&mut payload, str_len);
    payload.extend_from_slice(interface.as_bytes());
    payload.push(0);
    while payload.len() % 4 != 0 {
      payload.push(0);
    }
    push_u32(&mut payload, version);
    wl_message(registry_id, 0, &payload)
  }

  fn read_wl_message(stream: &mut std::os::unix::net::UnixStream) -> std::io::Result<(u32, u16, Vec<u8>)> {
    use std::io::Read as _;
    let mut header = [0u8; 8];
    stream.read_exact(&mut header)?;
    let object_id = u32::from_ne_bytes(header[0..4].try_into().unwrap());
    let size_op = u32::from_ne_bytes(header[4..8].try_into().unwrap());
    let size = (size_op >> 16) as usize;
    let opcode = (size_op & 0xffff) as u16;
    let mut payload = vec![0u8; size.saturating_sub(8)];
    stream.read_exact(&mut payload)?;
    Ok((object_id, opcode, payload))
  }

  fn setup_mock_screencopy(
    manager_version: u32,
  ) -> (Connection, wayland_client::EventQueue<State>, State, std::os::unix::net::UnixStream, u32) {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;

    let (client_sock, mut server_sock) = UnixStream::pair().unwrap();
    server_sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let server = std::thread::spawn(move || {
      let mut registry_id = 0u32;
      let mut sync_id = 0u32;
      for _ in 0..2 {
        let (obj, op, payload) = read_wl_message(&mut server_sock).unwrap();
        assert_eq!(obj, 1);
        let new_id = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
        if op == 1 {
          registry_id = new_id;
        } else if op == 0 {
          sync_id = new_id;
        }
      }
      server_sock.write_all(&wl_global_event(registry_id, 1, "zwlr_screencopy_manager_v1", manager_version)).unwrap();
      server_sock.write_all(&wl_global_event(registry_id, 2, "wl_shm", 1)).unwrap();
      server_sock.write_all(&wl_global_event(registry_id, 3, "wl_output", 4)).unwrap();
      server_sock.write_all(&wl_message(sync_id, 0, &0u32.to_ne_bytes())).unwrap();
      server_sock.write_all(&wl_message(1, 1, &sync_id.to_ne_bytes())).unwrap();
      server_sock.flush().unwrap();
      server_sock
    });

    let connection = Connection::from_socket(client_sock).unwrap();
    let (globals, queue) = registry_queue_init::<State>(&connection).unwrap();
    let mut server_sock = server.join().unwrap();

    let qh = queue.handle();
    let manager: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, ()).unwrap();
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let output_global = globals.contents().clone_list().into_iter().find(|g| g.interface == "wl_output").unwrap();
    let wl_output = globals.registry().bind::<WlOutput, _, _>(output_global.name, output_global.version.min(4), &qh, 0);

    let mut state = State::new(manager.version() >= 3);
    state.shm = Some(shm);
    state.outputs.push(OutputInfo {
      wl_output: wl_output.clone(),
      name: Some("DP-1".into()),
      transform: Transform::Normal,
      logical_position: Some((0, 0)),
      logical_size: Some((2, 1)),
    });
    let frame = manager.capture_output(0, &wl_output, &qh, ());
    let frame_id = frame.id().protocol_id();
    state.frame = Some(frame);
    connection.flush().unwrap();

    // Drain the 3 bind requests and capture_output on the server side.
    for _ in 0..4 {
      let _ = read_wl_message(&mut server_sock).unwrap();
    }

    (connection, queue, state, server_sock, frame_id)
  }

  fn send_buffer_event(server: &mut std::os::unix::net::UnixStream, frame_id: u32, format: u32, width: u32, height: u32, stride: u32) {
    use std::io::Write as _;
    let mut payload = Vec::new();
    push_u32(&mut payload, format);
    push_u32(&mut payload, width);
    push_u32(&mut payload, height);
    push_u32(&mut payload, stride);
    server.write_all(&wl_message(frame_id, 0, &payload)).unwrap();
    server.flush().unwrap();
  }

  fn send_buffer_done_event(server: &mut std::os::unix::net::UnixStream, frame_id: u32) {
    use std::io::Write as _;
    server.write_all(&wl_message(frame_id, 6, &[])).unwrap();
    server.flush().unwrap();
  }

  fn read_and_dispatch(queue: &mut wayland_client::EventQueue<State>, state: &mut State) {
    if let Some(guard) = queue.prepare_read() {
      guard.read().unwrap();
    }
    queue.dispatch_pending(state).unwrap();
  }

  #[test]
  fn v3_unsupported_format_before_supported_does_not_abort_before_buffer_done() {
    let (connection, mut queue, mut state, mut server_sock, frame_id) = setup_mock_screencopy(3);

    send_buffer_event(&mut server_sock, frame_id, u32::from(wl_shm::Format::Xbgr2101010), 2, 1, 8);
    read_and_dispatch(&mut queue, &mut state);
    assert!(state.error.is_none(), "v3 must not set fatal error before BufferDone: {:?}", state.error);
    assert!(state.buffer.is_none());

    send_buffer_event(&mut server_sock, frame_id, u32::from(wl_shm::Format::Xrgb8888), 2, 1, 8);
    read_and_dispatch(&mut queue, &mut state);
    assert!(state.error.is_none(), "supported v3 format must leave error clear: {:?}", state.error);
    assert!(state.buffer.is_none(), "v3 must wait for BufferDone before copying");

    send_buffer_done_event(&mut server_sock, frame_id);
    read_and_dispatch(&mut queue, &mut state);
    connection.flush().unwrap();
    assert!(state.error.is_none(), "unexpected error after BufferDone: {:?}", state.error);
    assert!(state.buffer.is_some());
    assert_eq!(state.buffer.as_ref().unwrap().format(), wl_shm::Format::Xrgb8888);
  }

  #[test]
  fn v3_only_unsupported_format_reports_format_error_on_buffer_done() {
    let (_connection, mut queue, mut state, mut server_sock, frame_id) = setup_mock_screencopy(3);

    send_buffer_event(&mut server_sock, frame_id, u32::from(wl_shm::Format::Xbgr2101010), 2, 1, 8);
    read_and_dispatch(&mut queue, &mut state);
    assert!(state.error.is_none(), "v3 must wait for BufferDone before failing: {:?}", state.error);

    send_buffer_done_event(&mut server_sock, frame_id);
    read_and_dispatch(&mut queue, &mut state);
    let error = state.error.as_deref().expect("expected format error after BufferDone");
    assert!(error.contains("Xbgr2101010"), "expected unsupported format detail, got: {error}");
  }

  #[test]
  fn v2_duplicate_buffer_event_sends_frame_copy_only_once() {
    let (connection, mut queue, mut state, mut server_sock, frame_id) = setup_mock_screencopy(2);

    send_buffer_event(&mut server_sock, frame_id, u32::from(wl_shm::Format::Xrgb8888), 2, 1, 8);
    send_buffer_event(&mut server_sock, frame_id, u32::from(wl_shm::Format::Argb8888), 2, 1, 8);
    read_and_dispatch(&mut queue, &mut state);
    connection.flush().unwrap();
    drop(state);
    drop(queue);
    drop(connection);

    let mut copy_count = 0usize;
    while let Ok((obj, op, _payload)) = read_wl_message(&mut server_sock) {
      if obj == frame_id && op == 0 {
        copy_count += 1;
      }
    }
    assert_eq!(copy_count, 1, "v1/v2 frame must issue frame.copy at most once");
  }

  fn mock_registry_connection(globals: &[(&str, u32)]) -> (Connection, std::thread::JoinHandle<std::os::unix::net::UnixStream>) {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;

    let globals: Vec<(String, u32)> = globals.iter().map(|(name, ver)| ((*name).to_string(), *ver)).collect();
    let (client_sock, mut server_sock) = UnixStream::pair().unwrap();
    server_sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let handle = std::thread::spawn(move || {
      let mut registry_id = 0u32;
      let mut sync_id = 0u32;
      for _ in 0..2 {
        let (obj, op, payload) = read_wl_message(&mut server_sock).unwrap();
        assert_eq!(obj, 1);
        let new_id = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
        if op == 1 {
          registry_id = new_id;
        } else if op == 0 {
          sync_id = new_id;
        }
      }
      for (index, (interface, version)) in globals.iter().enumerate() {
        server_sock.write_all(&wl_global_event(registry_id, (index + 1) as u32, interface, *version)).unwrap();
      }
      server_sock.write_all(&wl_message(sync_id, 0, &0u32.to_ne_bytes())).unwrap();
      server_sock.write_all(&wl_message(1, 1, &sync_id.to_ne_bytes())).unwrap();
      server_sock.flush().unwrap();
      server_sock
    });

    (Connection::from_socket(client_sock).unwrap(), handle)
  }

  #[test]
  fn probe_available_requires_xdg_output_manager() {
    let (connection, handle) = mock_registry_connection(&[
      ("zwlr_screencopy_manager_v1", 3),
      ("wl_shm", 1),
      ("wl_output", 4),
    ]);
    let missing_xdg = probe_available_on(&connection);
    let _server = handle.join().unwrap();
    assert!(missing_xdg.is_err(), "probe_available must reject registries missing zxdg_output_manager_v1");

    let (connection, handle) = mock_registry_connection(&[
      ("zwlr_screencopy_manager_v1", 3),
      ("wl_shm", 1),
      ("wl_output", 4),
      ("zxdg_output_manager_v1", 3),
    ]);
    let complete = probe_available_on(&connection);
    let _server = handle.join().unwrap();
    assert!(complete.is_ok(), "probe_available should succeed when all required globals are present: {complete:?}");
  }
}
