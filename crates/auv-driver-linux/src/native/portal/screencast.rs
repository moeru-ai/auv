use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType, Stream};
use ashpd::desktop::{PersistMode, Session};
use ashpd::enumflags2::BitFlags;
use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::Rect;
use auv_driver_common::{CaptureStream, FrameSink, StreamConfig};

use crate::error::backend;

use super::persistence::{RestoreTokenKind, RestoreTokenStore};
use super::request::{run, run_with_consent, session_connection};
use super::stream::NodeStream;

#[derive(Debug)]
pub struct ScreenCastFrame {
  pub stream: ScreenCastStream,
  pub image: image::RgbaImage,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenCastStream {
  pub id: u32,
  pub position: Option<(i32, i32)>,
  pub size: Option<(i32, i32)>,
  pub source_type: Option<u32>,
  pub mapping_id: Option<String>,
}

impl ScreenCastStream {
  pub fn logical_rect(&self) -> Option<Rect> {
    let (x, y) = self.position?;
    let (width, height) = self.size?;
    if width <= 0 || height <= 0 {
      return None;
    }
    Some(Rect::new(f64::from(x), f64::from(y), f64::from(width), f64::from(height)))
  }
}

// Map Portal stream metadata to AUV's logical desktop geometry. PipeWire serial
// metadata has no AUV consumer; connection routing uses the advertised node ID.
impl From<&Stream> for ScreenCastStream {
  fn from(stream: &Stream) -> Self {
    Self {
      id: stream.pipe_wire_node_id(),
      position: stream.position(),
      size: stream.size(),
      source_type: stream.source_type().map(|source| source as u32),
      mapping_id: stream.mapping_id().or(stream.id()).map(str::to_owned),
    }
  }
}

#[derive(Debug)]
pub struct ScreenCastSession {
  screencast: Screencast,
  session: Session<Screencast>,
  streams: Vec<ScreenCastStream>,
  nodes: NodePool<NodeStream>,
}

impl ScreenCastSession {
  pub fn open_monitor(restore_tokens: Option<&RestoreTokenStore>, app_id: Option<&ashpd::AppID>) -> DriverResult<Self> {
    let connection = session_connection(app_id)?;
    let screencast = run("open ScreenCast", Screencast::with_connection(connection))?;
    let session = run("create screencast session", screencast.create_session(Default::default()))?;
    let mut capture = Self {
      screencast,
      session,
      streams: Vec::new(),
      nodes: NodePool::default(),
    };
    let persistent = restore_tokens.is_some() && capture.screencast.version() >= 4;
    let start = |restore: Option<&str>| {
      run_with_consent("start screencast session", async {
        let mut options = SelectSourcesOptions::default()
          .set_sources(BitFlags::from(SourceType::Monitor))
          .set_multiple(true)
          .set_cursor_mode(CursorMode::Hidden);
        if persistent {
          options = options.set_persist_mode(PersistMode::ExplicitlyRevoked).set_restore_token(restore);
        }
        capture.screencast.select_sources(&capture.session, options).await?.response()?;
        capture.screencast.start(&capture.session, None, Default::default()).await?.response()
      })
    };
    let selected = if let Some(store) = restore_tokens.filter(|_| persistent) {
      store.rotate(RestoreTokenKind::ScreenCast, |current| {
        let selected = start(current)?;
        let replacement = selected.restore_token().map(str::to_owned);
        Ok((selected, replacement))
      })?
    } else {
      start(None)?
    };
    capture.streams = selected.streams().iter().map(ScreenCastStream::from).collect();
    if capture.streams.is_empty() {
      return Err(backend("screencast portal started without streams"));
    }
    Ok(capture)
  }

  /// The newest frame of the monitor that contains `target_bounds`: a frame
  /// newer than the call, or the current one when the screen is static.
  pub fn capture_monitor_frame(&mut self, target_bounds: Option<Rect>) -> DriverResult<ScreenCastFrame> {
    let (stream, node) = self.node(target_bounds)?;
    let frame = node.capture_fresh();
    let image = frame.and_then(|frame| frame.pixels.to_rgba());
    if image.is_err() && !node.is_alive() {
      self.nodes.remove(stream.id);
    }
    Ok(ScreenCastFrame {
      stream,
      image: image?,
    })
  }

  /// Pushes every new frame of the monitor that contains `target_bounds` to
  /// `sink` until the returned stream stops. The stream shares the node with
  /// one-shot captures of the same monitor.
  pub fn open_monitor_stream(
    &mut self,
    target_bounds: Option<Rect>,
    config: StreamConfig,
    sink: Arc<dyn FrameSink>,
  ) -> DriverResult<Box<dyn CaptureStream>> {
    let (_, node) = self.node(target_bounds)?;
    node.subscribe(config, sink)
  }

  fn node(&mut self, target_bounds: Option<Rect>) -> DriverResult<(ScreenCastStream, Arc<NodeStream>)> {
    let stream = select_stream(&self.streams, target_bounds)?.clone();
    // The portal stream position and size are the monitor's logical bounds;
    // a portal without them falls back to the requested display bounds.
    let bounds = stream.logical_rect().or(target_bounds).unwrap_or_else(|| Rect::new(0.0, 0.0, 0.0, 0.0));
    let node = self.nodes.get_or_open(stream.id, || {
      let fd = run("open PipeWire remote", self.screencast.open_pipe_wire_remote(&self.session, Default::default()))?;
      NodeStream::open(fd, stream.id, bounds)
    })?;
    Ok((stream, node))
  }
}

impl Drop for ScreenCastSession {
  fn drop(&mut self) {
    self.nodes.clear();
    let _ = run("close screencast session", self.session.close());
  }
}

fn select_stream(streams: &[ScreenCastStream], target_bounds: Option<Rect>) -> DriverResult<&ScreenCastStream> {
  if let Some(target_bounds) = target_bounds {
    return streams
      .iter()
      .find(|stream| stream.logical_rect().is_some_and(|rect| rect_contains_rect(rect, target_bounds)))
      .ok_or_else(|| backend(format!("no screencast stream contains target bounds {:?}; streams={streams:?}", target_bounds)));
  }
  streams.first().ok_or_else(|| backend("screencast start response contained no streams"))
}

fn rect_contains_rect(container: Rect, candidate: Rect) -> bool {
  candidate.origin.x >= container.origin.x
    && candidate.origin.y >= container.origin.y
    && candidate.origin.x + candidate.size.width <= container.origin.x + container.size.width
    && candidate.origin.y + candidate.size.height <= container.origin.y + container.size.height
}

/// A PipeWire consumer the pool can reuse while it is alive.
trait NodeConsumer {
  fn is_alive(&self) -> bool;
}

impl NodeConsumer for NodeStream {
  fn is_alive(&self) -> bool {
    NodeStream::is_alive(self)
  }
}

/// One connected consumer per portal node, shared by one-shot captures and
/// capture streams. A consumer whose worker stopped is replaced on next use.
struct NodePool<T> {
  nodes: HashMap<u32, Arc<T>>,
}

impl<T> Default for NodePool<T> {
  fn default() -> Self {
    Self {
      nodes: HashMap::new(),
    }
  }
}

impl<T> fmt::Debug for NodePool<T> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.debug_struct("NodePool").field("node_ids", &self.nodes.keys()).finish()
  }
}

impl<T: NodeConsumer> NodePool<T> {
  fn get_or_open(&mut self, node_id: u32, open: impl FnOnce() -> DriverResult<Arc<T>>) -> DriverResult<Arc<T>> {
    if let Some(node) = self.nodes.get(&node_id).filter(|node| node.is_alive()) {
      return Ok(Arc::clone(node));
    }
    self.nodes.remove(&node_id);
    let node = open()?;
    self.nodes.insert(node_id, Arc::clone(&node));
    Ok(node)
  }

  fn remove(&mut self, node_id: u32) {
    self.nodes.remove(&node_id);
  }

  fn clear(&mut self) {
    self.nodes.clear();
  }
}

#[cfg(test)]
#[path = "screencast_test.rs"]
mod tests;
