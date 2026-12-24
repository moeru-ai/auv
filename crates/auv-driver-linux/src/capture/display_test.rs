use super::*;

#[test]
fn display_resolution_prefers_primary() {
  let targets = vec![
    DisplayTarget {
      display: display("left", false),
    },
    DisplayTarget {
      display: display("primary", true),
    },
  ];

  let selected = resolve_target(&targets, None).expect("display resolves");

  assert_eq!(selected.display.id, "primary");
}

fn display(id: &str, is_primary: bool) -> Display {
  Display {
    id: id.to_string(),
    name: None,
    frame: Rect::new(0.0, 0.0, 100.0, 100.0),
    coordinate_space: CoordinateSpace::Screen,
    scale_factor: 1.0,
    is_primary,
    is_builtin: None,
  }
}

// ROOT CAUSE:
//
// If the uinput backend moved the pointer, it read the output layout through
// `list_displays()`, which opened a new Wayland connection and waited for
// three roundtrips (registry, `wl_output`, `xdg_output`) on every move.
//
// Before the fix, every uinput move paid a connection setup and compositor
// roundtrips. The fix keeps one `OutputLayout` per input session: later calls
// apply output events that already arrived, without blocking, and wait for
// the compositor only when a new output still lacks its geometry.
#[cfg(target_os = "linux")]
mod output_layout {
  use std::os::unix::net::UnixStream;
  use std::sync::{Arc, mpsc};
  use std::thread;
  use std::time::Duration;

  use wayland_protocols::xdg::xdg_output::zv1::server::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
  };
  use wayland_server::backend::{ClientData, GlobalId};
  use wayland_server::protocol::wl_output::{self, WlOutput};
  use wayland_server::{Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource};

  use super::super::OutputLayout;

  /// Logical x, y, width and height of a fake output.
  type OutputRect = (i32, i32, i32, i32);

  #[test]
  fn output_layout_follows_hotplug_and_moves_without_waiting_for_the_compositor() {
    let compositor = FakeCompositor::start(&[("A", (0, 0, 1920, 1080))]);
    let mut layout = OutputLayout::with_connection(&compositor.connection).expect("layout opens");
    assert_eq!(frames(&mut layout), vec![("A".to_owned(), (0.0, 0.0, 1920.0, 1080.0))]);

    // A hotplugged output is bound and its geometry is awaited once.
    compositor.send(Command::Add("B", (1920, 0, 1280, 720)));
    assert_eq!(
      frames(&mut layout),
      vec![
        ("A".to_owned(), (0.0, 0.0, 1920.0, 1080.0)),
        ("B".to_owned(), (1920.0, 0.0, 1280.0, 720.0)),
      ]
    );

    // With the compositor no longer answering, a call that waited for a
    // roundtrip would block. Changes it already sent must still apply.
    compositor.send(Command::Move("A", (0, 720)));
    compositor.send(Command::Pause);
    let (layout, moved) = within_timeout(layout, |layout| {
      let mut last = Vec::new();
      for _ in 0..100 {
        last = frames(layout);
      }
      last
    });
    assert_eq!(
      moved,
      vec![
        ("A".to_owned(), (0.0, 720.0, 1920.0, 1080.0)),
        ("B".to_owned(), (1920.0, 0.0, 1280.0, 720.0)),
      ]
    );

    compositor.send(Command::Remove("B"));
    let (_, removed) = within_timeout(layout, frames);
    assert_eq!(removed, vec![("A".to_owned(), (0.0, 720.0, 1920.0, 1080.0))]);
  }

  fn frames(layout: &mut OutputLayout) -> Vec<(String, (f64, f64, f64, f64))> {
    layout
      .targets()
      .expect("targets resolve")
      .into_iter()
      .map(|target| {
        let frame = target.display.frame;
        (target.display.id, (frame.origin.x, frame.origin.y, frame.size.width, frame.size.height))
      })
      .collect()
  }

  /// Runs `call` on another thread and fails instead of hanging when it
  /// blocks on a compositor that stopped answering.
  fn within_timeout<T: Send + 'static>(
    mut layout: OutputLayout,
    call: impl FnOnce(&mut OutputLayout) -> T + Send + 'static,
  ) -> (OutputLayout, T) {
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
      let value = call(&mut layout);
      let _ = done.send((layout, value));
    });
    result.recv_timeout(Duration::from_secs(5)).expect("output layout call waited for the compositor")
  }

  enum Command {
    Add(&'static str, OutputRect),
    Move(&'static str, (i32, i32)),
    Remove(&'static str),
    Pause,
  }

  /// One client connection to an in-process compositor that advertises
  /// `wl_output` v4 and `zxdg_output_manager_v1` v3.
  struct FakeCompositor {
    connection: wayland_client::Connection,
    commands: mpsc::Sender<Command>,
    applied: mpsc::Receiver<()>,
  }

  impl FakeCompositor {
    fn start(outputs: &[(&'static str, OutputRect)]) -> Self {
      let (client_socket, server_socket) = UnixStream::pair().expect("socket pair");
      let (commands, command_queue) = mpsc::channel();
      let (applied_sender, applied) = mpsc::channel();
      let outputs = outputs.to_vec();
      thread::spawn(move || {
        let mut display = Display::<State>::new().expect("server display");
        let mut handle = display.handle();
        handle.create_global::<State, ZxdgOutputManagerV1, ()>(3, ());
        let mut state = State::default();
        for (name, rect) in outputs {
          state.add(&handle, name, rect);
        }
        handle.insert_client(server_socket, Arc::new(TestClient)).expect("insert client");
        let mut paused = false;
        loop {
          match command_queue.try_recv() {
            Ok(command) => {
              match command {
                Command::Add(name, rect) => state.add(&handle, name, rect),
                Command::Move(name, position) => state.move_output(name, position),
                Command::Remove(name) => state.remove(&handle, name),
                Command::Pause => paused = true,
              }
              display.flush_clients().expect("flush clients");
              let _ = applied_sender.send(());
            }
            Err(mpsc::TryRecvError::Disconnected) => return,
            Err(mpsc::TryRecvError::Empty) => {}
          }
          if !paused {
            let _ = display.dispatch_clients(&mut state);
            let _ = display.flush_clients();
          }
          thread::sleep(Duration::from_millis(1));
        }
      });
      Self {
        connection: wayland_client::Connection::from_socket(client_socket).expect("client connection"),
        commands,
        applied,
      }
    }

    /// Returns after the compositor applied `command` and flushed its events.
    fn send(&self, command: Command) {
      self.commands.send(command).expect("compositor running");
      self.applied.recv_timeout(Duration::from_secs(5)).expect("compositor applied the command");
    }
  }

  struct TestClient;
  impl ClientData for TestClient {}

  struct FakeOutput {
    name: &'static str,
    rect: OutputRect,
    global: Option<GlobalId>,
    xdg_outputs: Vec<ZxdgOutputV1>,
    wl_outputs: Vec<WlOutput>,
  }

  #[derive(Default)]
  struct State {
    outputs: Vec<FakeOutput>,
  }

  impl State {
    fn add(&mut self, handle: &DisplayHandle, name: &'static str, rect: OutputRect) {
      let global = handle.create_global::<State, WlOutput, usize>(4, self.outputs.len());
      self.outputs.push(FakeOutput {
        name,
        rect,
        global: Some(global),
        xdg_outputs: Vec::new(),
        wl_outputs: Vec::new(),
      });
    }

    fn move_output(&mut self, name: &str, (x, y): (i32, i32)) {
      let output = self.outputs.iter_mut().find(|output| output.name == name).expect("known output");
      output.rect.0 = x;
      output.rect.1 = y;
      for xdg_output in &output.xdg_outputs {
        xdg_output.logical_position(x, y);
      }
      for wl_output in &output.wl_outputs {
        wl_output.done();
      }
    }

    fn remove(&mut self, handle: &DisplayHandle, name: &str) {
      let output = self.outputs.iter_mut().find(|output| output.name == name).expect("known output");
      handle.remove_global::<State>(output.global.take().expect("output advertised"));
    }
  }

  impl GlobalDispatch<WlOutput, usize> for State {
    fn bind(state: &mut Self, _: &DisplayHandle, _: &Client, resource: New<WlOutput>, index: &usize, data_init: &mut DataInit<'_, Self>) {
      let wl_output = data_init.init(resource, *index);
      let output = &mut state.outputs[*index];
      wl_output.name(output.name.to_owned());
      wl_output.mode(wl_output::Mode::Current, output.rect.2, output.rect.3, 60_000);
      wl_output.done();
      output.wl_outputs.push(wl_output);
    }
  }

  impl Dispatch<WlOutput, usize> for State {
    fn request(_: &mut Self, _: &Client, _: &WlOutput, _: wl_output::Request, _: &usize, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {}
  }

  impl GlobalDispatch<ZxdgOutputManagerV1, ()> for State {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<ZxdgOutputManagerV1>, _: &(), data_init: &mut DataInit<'_, Self>) {
      data_init.init(resource, ());
    }
  }

  impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn request(
      state: &mut Self,
      _: &Client,
      _: &ZxdgOutputManagerV1,
      request: zxdg_output_manager_v1::Request,
      _: &(),
      _: &DisplayHandle,
      data_init: &mut DataInit<'_, Self>,
    ) {
      let zxdg_output_manager_v1::Request::GetXdgOutput {
        id,
        output: wl_output,
      } = request
      else {
        return;
      };
      let index = *wl_output.data::<usize>().expect("output index");
      let xdg_output = data_init.init(id, index);
      let output = &mut state.outputs[index];
      xdg_output.logical_position(output.rect.0, output.rect.1);
      xdg_output.logical_size(output.rect.2, output.rect.3);
      wl_output.done();
      output.xdg_outputs.push(xdg_output);
    }
  }

  impl Dispatch<ZxdgOutputV1, usize> for State {
    fn request(
      _: &mut Self,
      _: &Client,
      _: &ZxdgOutputV1,
      _: zxdg_output_v1::Request,
      _: &usize,
      _: &DisplayHandle,
      _: &mut DataInit<'_, Self>,
    ) {
    }
  }
}
