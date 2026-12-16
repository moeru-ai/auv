//! Times AUV's own pointer calls under one `InputPacing` profile.
//!
//! This measures how long each driver call blocks the caller, which includes the
//! backend's fixed waits. It does not measure when an application receives the
//! event; that needs a receiver with its own timestamps.
//!
//! The probe moves and clicks the real pointer at `X Y`. Pick a point where a
//! click is harmless, for example empty desktop space.
//!
//! ```text
//! AUV_INPUT_PACING=minimal cargo run -p auv-driver --example input_pacing_probe -- X Y [REPEATS]
//! ```
//!
//! Linux also reads `AUV_LINUX_INPUT_BACKEND` (`portal` or `uinput`) and
//! `AUV_LINUX_UINPUT_LAYOUT_CACHE` (`0` or `1`).
use std::time::{Duration, Instant};

use auv_driver::{Click, ClickModifiers, Driver, DriverResult, InputPacing, LocalDriver, MouseButton, Point};

fn main() -> DriverResult<()> {
  let args = std::env::args().skip(1).collect::<Vec<_>>();
  let (Some(x), Some(y)) = (args.first().and_then(|v| v.parse::<f64>().ok()), args.get(1).and_then(|v| v.parse::<f64>().ok())) else {
    eprintln!("usage: input_pacing_probe X Y [REPEATS]");
    std::process::exit(2);
  };
  let repeats = args.get(2).and_then(|value| value.parse::<usize>().ok()).unwrap_or(10);
  let pacing = InputPacing::from_env()?;
  let driver = configure(LocalDriver::new().with_input_pacing(pacing));
  let session = driver.open_local()?;
  let input = session.input();
  let point = Point::new(x, y);
  let shift = ClickModifiers {
    shift: true,
    ..ClickModifiers::default()
  };

  println!("# pacing={pacing:?}");
  println!("action,index,elapsed_ms");
  // The first call opens the platform input session (uinput device creation
  // and its device-ready wait on Linux), so report it separately.
  report("first_move", 0, time(|| input.move_to(point).map(drop))?);
  for index in 0..repeats {
    report("move", index, time(|| input.move_to(point).map(drop))?);
  }
  for index in 0..repeats {
    report("click", index, time(|| input.click_at(point, MouseButton::Left, Click::Single, ClickModifiers::default()).map(drop))?);
  }
  for index in 0..repeats {
    report("shift_click", index, time(|| input.click_at(point, MouseButton::Left, Click::Single, shift).map(drop))?);
  }
  Ok(())
}

#[cfg(target_os = "linux")]
fn configure(driver: LocalDriver) -> LocalDriver {
  let backend = match std::env::var("AUV_LINUX_INPUT_BACKEND").as_deref() {
    Ok("uinput") => auv_driver::LinuxInputBackend::Uinput,
    _ => auv_driver::LinuxInputBackend::Portal,
  };
  let cache = std::env::var("AUV_LINUX_UINPUT_LAYOUT_CACHE").as_deref() == Ok("1");
  driver.with_linux_input_backend(backend).with_linux_uinput_layout_cache(cache)
}

#[cfg(not(target_os = "linux"))]
fn configure(driver: LocalDriver) -> LocalDriver {
  driver
}

fn time(action: impl FnOnce() -> DriverResult<()>) -> DriverResult<Duration> {
  let started = Instant::now();
  action()?;
  Ok(started.elapsed())
}

fn report(action: &str, index: usize, elapsed: Duration) {
  println!("{action},{index},{:.3}", elapsed.as_secs_f64() * 1000.0);
}
