use auv_driver_common::display::Display;
use auv_driver_common::error::DriverResult;
#[cfg(any(target_os = "linux", test))]
use auv_driver_common::geometry::CoordinateSpace;
use auv_driver_common::geometry::Rect;

use crate::error::{backend, not_found};

const WAYLAND_DISPLAY_BACKEND: &str = "wayland.xdg-output";

#[cfg(target_os = "linux")]
use wayland_client::globals::GlobalListContents;
#[cfg(target_os = "linux")]
use wayland_client::protocol::wl_output::WlOutput;
#[cfg(target_os = "linux")]
use wayland_client::{
  Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
  protocol::{
    wl_output::{self},
    wl_registry::{self, WlRegistry},
  },
};
#[cfg(target_os = "linux")]
use wayland_protocols::xdg::xdg_output::zv1::client::{
  zxdg_output_manager_v1::ZxdgOutputManagerV1,
  zxdg_output_v1::{self, ZxdgOutputV1},
};

#[derive(Clone, Debug)]
pub struct DisplayTarget {
  pub display: Display,
}

#[cfg(target_os = "linux")]
pub fn list_targets() -> DriverResult<Vec<DisplayTarget>> {
  // TODO(wayland-output-cache): capture still opens a connection and waits
  // for the output geometry per call. A resident `OutputLayout` tracks
  // hotplug (the uinput input session holds one), but sharing one with the
  // capture paths needs an owner decision on where the driver session keeps
  // it and how a broken connection is reopened. Trigger: a capture profile
  // that shows the per-call cost.
  OutputLayout::open()?.targets()
}

#[cfg(not(target_os = "linux"))]
pub fn list_targets() -> DriverResult<Vec<DisplayTarget>> {
  Err(auv_driver_common::error::DriverError::unsupported("display.list"))
}

pub fn resolve_target(targets: &[DisplayTarget], selector: Option<&str>) -> DriverResult<DisplayTarget> {
  if let Some(selector) = selector {
    let selector = selector.trim();
    return targets
      .iter()
      .find(|target| target.display.id == selector || target.display.name.as_deref().is_some_and(|display_ref| display_ref == selector))
      .cloned()
      .ok_or_else(|| not_found(format!("display {selector:?}")));
  }

  targets.iter().find(|target| target.display.is_primary).or_else(|| targets.first()).cloned().ok_or_else(|| not_found("primary display"))
}

pub fn resolve_for_region(targets: &[DisplayTarget], selector: Option<&str>, region: Rect) -> DriverResult<DisplayTarget> {
  let selected = if selector.is_some() {
    vec![resolve_target(targets, selector)?]
  } else {
    targets.to_vec()
  };
  selected.into_iter().find(|target| rect_contains_rect(target.display.frame, region)).ok_or_else(|| not_found("display containing region"))
}

pub fn selected_target_or_none(selector: Option<&str>) -> DriverResult<Option<DisplayTarget>> {
  let targets = match list_targets() {
    Ok(targets) => targets,
    Err(error) if selector.is_some() => {
      return Err(backend(format!("failed to resolve selected display via {WAYLAND_DISPLAY_BACKEND}: {error}")));
    }
    Err(_) => return Ok(None),
  };
  resolve_target(&targets, selector).map(Some)
}

fn rect_contains_rect(container: Rect, candidate: Rect) -> bool {
  candidate.origin.x >= container.origin.x
    && candidate.origin.y >= container.origin.y
    && candidate.origin.x + candidate.size.width <= container.origin.x + container.size.width
    && candidate.origin.y + candidate.size.height <= container.origin.y + container.size.height
}

/// Output metadata kept current on one resident Wayland connection.
///
/// `open` binds every `wl_output` with a persistent `xdg_output` and reads the
/// layout once. Each later `targets` call first applies the output events the
/// compositor has already sent (hotplug, mode or position changes) through a
/// non-blocking read, so callers on a hot path, such as the uinput pointer,
/// neither reconnect nor wait for a roundtrip per call.
///
/// NOTICE: events are applied as they are read, not double-buffered until
/// `wl_output.done`. A call that races a layout change in flight can see the
/// old geometry or, for one call, part of the new one. The compositor sends one
/// change as a single batch, so this window is one read. Double-buffer on
/// `done` if a live probe ever shows a torn layout.
#[cfg(target_os = "linux")]
pub(crate) struct OutputLayout {
  // The queue owns the connection; dropping it closes the connection.
  queue: EventQueue<WaylandDisplayState>,
  state: WaylandDisplayState,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for OutputLayout {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter.debug_struct("OutputLayout").field("outputs", &self.state.outputs.len()).finish_non_exhaustive()
  }
}

#[cfg(target_os = "linux")]
impl OutputLayout {
  pub(crate) fn open() -> DriverResult<Self> {
    let connection = Connection::connect_to_env().map_err(|error| backend(format!("failed to connect to Wayland compositor: {error}")))?;
    Self::with_connection(&connection)
  }

  fn with_connection(connection: &Connection) -> DriverResult<Self> {
    use wayland_client::globals::registry_queue_init;

    let (globals, mut queue) = registry_queue_init::<WaylandDisplayState>(connection)
      .map_err(|error| backend(format!("failed to initialize Wayland registry: {error}")))?;
    let qh = queue.handle();
    let output_manager = globals
      .bind::<ZxdgOutputManagerV1, _, _>(&qh, 3..=3, ())
      .map_err(|error| backend(format!("failed to bind xdg-output manager: {error}")))?;
    let mut state = WaylandDisplayState {
      output_manager: Some(output_manager),
      outputs: Vec::new(),
    };
    for global in globals.contents().clone_list().into_iter().filter(|global| global.interface == "wl_output") {
      state.add_output(globals.registry(), global.name, global.version, &qh);
    }
    // One roundtrip sends the binds above and waits for every output's
    // metadata and xdg-output geometry.
    queue.roundtrip(&mut state).map_err(|error| backend(format!("failed to read Wayland output metadata: {error}")))?;
    Ok(Self { queue, state })
  }

  /// The current outputs, in the order the compositor advertised them.
  pub(crate) fn targets(&mut self) -> DriverResult<Vec<DisplayTarget>> {
    self.read_pending()?;
    if self.state.outputs.iter().any(|output| output.logical_position.is_none() || output.logical_size.is_none()) {
      // A new output (at open, or a hotplug just read) has no xdg-output
      // geometry until the compositor answers our bind. One roundtrip
      // flushes the bind and waits for that answer.
      self.queue.roundtrip(&mut self.state).map_err(|error| backend(format!("failed to read xdg-output logical geometry: {error}")))?;
    }
    if self.state.outputs.is_empty() {
      return Err(not_found("display"));
    }
    self.state.outputs.iter().enumerate().map(output_target).collect()
  }

  /// Applies the events already in the socket without blocking, and sends
  /// the requests that handling them queued (binds, releases).
  fn read_pending(&mut self) -> DriverResult<()> {
    let read_error = |error: wayland_client::backend::WaylandError| backend(format!("failed to read Wayland output events: {error}"));
    let dispatch_error = |error: wayland_client::DispatchError| backend(format!("failed to apply Wayland output events: {error}"));
    self.queue.dispatch_pending(&mut self.state).map_err(dispatch_error)?;
    // `None` means events are already queued; the dispatch below applies them.
    if let Some(guard) = self.queue.prepare_read() {
      match guard.read() {
        Ok(_) => {}
        Err(wayland_client::backend::WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(error) => return Err(read_error(error)),
      }
    }
    self.queue.dispatch_pending(&mut self.state).map_err(dispatch_error)?;
    self.queue.flush().map_err(read_error)
  }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
struct WaylandDisplayState {
  output_manager: Option<ZxdgOutputManagerV1>,
  outputs: Vec<WaylandOutputState>,
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct WaylandOutputState {
  /// The registry name, which `global_remove` refers to.
  global: u32,
  wl_output: WlOutput,
  xdg_output: Option<ZxdgOutputV1>,
  name: Option<String>,
  description: Option<String>,
  physical_size: Option<(i32, i32)>,
  logical_position: Option<(i32, i32)>,
  logical_size: Option<(i32, i32)>,
  scale: i32,
}

#[cfg(target_os = "linux")]
impl WaylandDisplayState {
  fn add_output(&mut self, registry: &WlRegistry, global: u32, version: u32, qh: &QueueHandle<Self>) {
    let wl_output = registry.bind::<WlOutput, _, _>(global, version.min(4), qh, ());
    let xdg_output = self.output_manager.as_ref().map(|manager| manager.get_xdg_output(&wl_output, qh, global));
    self.outputs.push(WaylandOutputState {
      global,
      wl_output,
      xdg_output,
      name: None,
      description: None,
      physical_size: None,
      logical_position: None,
      logical_size: None,
      scale: 1,
    });
  }

  fn remove_output(&mut self, global: u32) {
    let Some(index) = self.outputs.iter().position(|output| output.global == global) else {
      return;
    };
    let output = self.outputs.remove(index);
    if let Some(xdg_output) = output.xdg_output {
      xdg_output.destroy();
    }
    if output.wl_output.version() >= 3 {
      output.wl_output.release();
    }
  }
}

#[cfg(target_os = "linux")]
impl Dispatch<WlRegistry, GlobalListContents> for WaylandDisplayState {
  fn event(
    state: &mut Self,
    registry: &WlRegistry,
    event: wl_registry::Event,
    _: &GlobalListContents,
    _: &Connection,
    qh: &QueueHandle<Self>,
  ) {
    match event {
      wl_registry::Event::Global {
        name,
        interface,
        version,
      } if interface == "wl_output" => state.add_output(registry, name, version, qh),
      // Unknown names (non-output globals) are ignored by `remove_output`.
      wl_registry::Event::GlobalRemove { name } => state.remove_output(name),
      _ => {}
    }
  }
}

#[cfg(target_os = "linux")]
impl Dispatch<WlOutput, ()> for WaylandDisplayState {
  fn event(state: &mut Self, wl_output: &WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
    let Some(output) = state.outputs.iter_mut().find(|output| output.wl_output == *wl_output) else {
      return;
    };

    match event {
      wl_output::Event::Name { name } => output.name = Some(name),
      wl_output::Event::Description { description } => output.description = Some(description),
      wl_output::Event::Mode { width, height, .. } => {
        output.physical_size = Some((width, height));
      }
      wl_output::Event::Scale { factor } => output.scale = factor,
      _ => {}
    }
  }
}

#[cfg(target_os = "linux")]
delegate_noop!(WaylandDisplayState: ignore ZxdgOutputManagerV1);

#[cfg(target_os = "linux")]
impl Dispatch<ZxdgOutputV1, u32> for WaylandDisplayState {
  fn event(state: &mut Self, _: &ZxdgOutputV1, event: zxdg_output_v1::Event, global: &u32, _: &Connection, _: &QueueHandle<Self>) {
    let Some(output) = state.outputs.iter_mut().find(|output| output.global == *global) else {
      return;
    };

    match event {
      zxdg_output_v1::Event::LogicalPosition { x, y } => {
        output.logical_position = Some((x, y));
      }
      zxdg_output_v1::Event::LogicalSize { width, height } => {
        output.logical_size = Some((width, height));
      }
      zxdg_output_v1::Event::Name { name } => {
        output.name.get_or_insert(name);
      }
      zxdg_output_v1::Event::Description { description } => {
        output.description.get_or_insert(description);
      }
      _ => {}
    }
  }
}

#[cfg(target_os = "linux")]
fn output_target((index, output): (usize, &WaylandOutputState)) -> DriverResult<DisplayTarget> {
  let (x, y) = output.logical_position.ok_or_else(|| backend("Wayland output is missing xdg-output logical_position"))?;
  let (width, height) = output.logical_size.ok_or_else(|| backend("Wayland output is missing xdg-output logical_size"))?;
  if width <= 0 || height <= 0 {
    return Err(backend(format!("Wayland output has invalid logical size {width}x{height}")));
  }

  let id = output.name.clone().unwrap_or_else(|| format!("wayland-output-{index}"));
  // NOTICE(wayland-primary-output): Wayland/xdg-output does not expose a
  // compositor-generic primary-output flag. AUV marks the first advertised
  // output primary only to preserve existing default display resolution.
  let is_primary = index == 0;
  let scale_factor = output
    .physical_size
    .filter(|(physical_width, _)| *physical_width > 0)
    .map(|(physical_width, _)| f64::from(physical_width) / f64::from(width))
    .unwrap_or_else(|| f64::from(output.scale.max(1)));

  Ok(DisplayTarget {
    display: Display {
      id,
      name: output.description.clone(),
      frame: Rect::new(f64::from(x), f64::from(y), f64::from(width), f64::from(height)),
      coordinate_space: CoordinateSpace::Screen,
      scale_factor,
      is_primary,
      is_builtin: None,
    },
  })
}

#[cfg(test)]
#[path = "display_test.rs"]
mod tests;
