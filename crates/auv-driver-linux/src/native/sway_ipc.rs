//! The part of Sway's IPC (`sway-ipc(7)`) that binds a window to its
//! compositor toplevel: `GET_TREE` lists every view with its client pid,
//! title, layout bounds and `foreign_toplevel_identifier`, the identifier
//! `ext_foreign_toplevel_handle_v1` announces for the same toplevel
//! (`sway/ipc-json.c` `ipc_json_describe_view`).
use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::Rect;
use serde::Deserialize;

use crate::error::backend;

/// One mapped Sway view (a toplevel window).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SwayView {
  pub(crate) pid: u32,
  pub(crate) title: Option<String>,
  pub(crate) app_id: Option<String>,
  /// The `ext_foreign_toplevel_handle_v1.identifier` of this view.
  pub(crate) toplevel_identifier: String,
  /// Logical layout bounds of the client content, without Sway's border and
  /// title bar.
  pub(crate) content: Rect,
}

/// `GET_TREE` from the Sway instance at `$SWAYSOCK`.
#[cfg(target_os = "linux")]
pub(crate) fn views(socket: &std::path::Path) -> DriverResult<Vec<SwayView>> {
  use std::io::{Read, Write};

  const MAGIC: &[u8; 6] = b"i3-ipc";
  const GET_TREE: u32 = 4;
  let mut stream = std::os::unix::net::UnixStream::connect(socket)
    .map_err(|error| backend(format!("connect to Sway IPC at {}: {error}", socket.display())))?;
  // NOTICE: a wedged compositor must not hang a stream open forever; a tree
  // reply is a few kilobytes and arrives in well under a millisecond.
  let timeout = Some(std::time::Duration::from_secs(2));
  stream
    .set_read_timeout(timeout)
    .and_then(|()| stream.set_write_timeout(timeout))
    .map_err(|error| backend(format!("Sway IPC: {error}")))?;
  let mut request = Vec::with_capacity(14);
  request.extend_from_slice(MAGIC);
  request.extend_from_slice(&0u32.to_ne_bytes());
  request.extend_from_slice(&GET_TREE.to_ne_bytes());
  stream.write_all(&request).map_err(|error| backend(format!("send Sway GET_TREE: {error}")))?;
  let mut header = [0u8; 14];
  stream.read_exact(&mut header).map_err(|error| backend(format!("read Sway GET_TREE reply: {error}")))?;
  if &header[..6] != MAGIC {
    return Err(backend("Sway IPC replied without the i3-ipc magic"));
  }
  let length = u32::from_ne_bytes(header[6..10].try_into().expect("4 bytes")) as usize;
  let mut payload = vec![0u8; length];
  stream.read_exact(&mut payload).map_err(|error| backend(format!("read Sway GET_TREE reply: {error}")))?;
  parse_views(&payload)
}

#[derive(Deserialize)]
struct Node {
  pid: Option<i64>,
  name: Option<String>,
  app_id: Option<String>,
  foreign_toplevel_identifier: Option<String>,
  rect: Option<IpcRect>,
  window_rect: Option<IpcRect>,
  #[serde(default)]
  nodes: Vec<Node>,
  #[serde(default)]
  floating_nodes: Vec<Node>,
}

#[derive(Clone, Copy, Deserialize)]
struct IpcRect {
  x: i64,
  y: i64,
  width: i64,
  height: i64,
}

/// Every view of a `GET_TREE` reply, tiled and floating. Views without a
/// toplevel identifier (unmapped, or a Sway before the field existed) are
/// skipped, because nothing can bind them to a capture source.
pub(crate) fn parse_views(payload: &[u8]) -> DriverResult<Vec<SwayView>> {
  let root: Node = serde_json::from_slice(payload).map_err(|error| backend(format!("parse Sway GET_TREE reply: {error}")))?;
  let mut views = Vec::new();
  let mut pending = vec![&root];
  while let Some(node) = pending.pop() {
    if let (Some(pid), Some(identifier), Some(rect), Some(window_rect)) =
      (node.pid, node.foreign_toplevel_identifier.as_ref(), node.rect, node.window_rect)
      && let Ok(pid) = u32::try_from(pid)
    {
      views.push(SwayView {
        pid,
        title: node.name.clone(),
        app_id: node.app_id.clone(),
        toplevel_identifier: identifier.clone(),
        // `window_rect` is the content box relative to the container `rect`.
        content: Rect::new(
          (rect.x + window_rect.x) as f64,
          (rect.y + window_rect.y) as f64,
          window_rect.width as f64,
          window_rect.height as f64,
        ),
      });
    }
    pending.extend(node.nodes.iter().chain(&node.floating_nodes));
  }
  Ok(views)
}

#[cfg(test)]
#[path = "sway_ipc_test.rs"]
mod tests;
