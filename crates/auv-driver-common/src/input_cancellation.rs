//! Cancellation shared by synchronous input operations.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::{DriverError, DriverResult};

/// A transport-owned signal that lets blocking input work release held state.
#[derive(Default)]
pub struct InputCancellation {
  cancelled: AtomicBool,
  waiters: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl InputCancellation {
  pub fn cancel(&self) {
    self.cancelled.store(true, Ordering::Release);
    for wake in self.waiters.lock().unwrap().iter() {
      wake();
    }
  }

  pub fn is_cancelled(&self) -> bool {
    self.cancelled.load(Ordering::Acquire)
  }

  /// Register a waiter's wakeup while its operation is active.
  pub(crate) fn register_wakeup(&self, wake: impl Fn() + Send + Sync + 'static) {
    self.waiters.lock().unwrap().push(Box::new(wake));
  }
}

thread_local! {
  static INPUT_CANCELLATION: RefCell<Option<Arc<InputCancellation>>> = const { RefCell::new(None) };
}

pub fn current_input_cancellation() -> Option<Arc<InputCancellation>> {
  INPUT_CANCELLATION.with(|value| value.borrow().clone())
}

/// Sleeps until `deadline`, returning `"{operation} cancelled"` as soon as the
/// current input operation is cancelled instead of polling.
pub fn wait_until(deadline: Instant, operation: &str) -> DriverResult<()> {
  let cancellation = current_input_cancellation();
  let signal = Arc::new((Mutex::new(()), Condvar::new()));
  if let Some(cancellation) = &cancellation {
    let wake = signal.clone();
    cancellation.register_wakeup(move || {
      // Serialize notification with the flag-check-to-wait transition.
      let _guard = wake.0.lock().unwrap();
      wake.1.notify_all();
    });
  }
  let mut guard = signal.0.lock().unwrap();
  loop {
    if cancellation.as_ref().is_some_and(|cancellation| cancellation.is_cancelled()) {
      return Err(DriverError::InvalidInput {
        message: format!("{operation} cancelled"),
      });
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
      return Ok(());
    }
    guard = signal.1.wait_timeout(guard, remaining).unwrap().0;
  }
}

/// Bind the transport's cancellation signal to synchronous native input work.
pub fn with_input_cancellation<T>(cancelled: Arc<InputCancellation>, action: impl FnOnce() -> T) -> T {
  struct Restore(Option<Arc<InputCancellation>>);

  impl Drop for Restore {
    fn drop(&mut self) {
      INPUT_CANCELLATION.with(|value| *value.borrow_mut() = self.0.take());
    }
  }

  let _restore = Restore(INPUT_CANCELLATION.with(|value| value.replace(Some(cancelled))));
  action()
}

#[cfg(test)]
mod tests {
  use std::sync::mpsc;
  use std::time::Duration;

  use super::*;

  // ROOT CAUSE:
  //
  // If cancellation arrived after the flag check but before the condvar wait,
  // the unlocked notification could be lost.
  //
  // Before the fix, the wait could sleep to its deadline after cancellation.
  // The fix synchronizes wakeup with the check-to-wait transition.
  #[test]
  fn cancellation_racing_with_wait_until_never_sleeps_to_the_deadline() {
    for attempt in 0..10_000 {
      let cancellation = Arc::new(InputCancellation::default());
      let waiting = cancellation.clone();
      let (done_tx, done_rx) = mpsc::channel();
      let waiter = std::thread::spawn(move || {
        let result = with_input_cancellation(waiting, || wait_until(Instant::now() + Duration::from_secs(1), "test input"));
        done_tx.send(result).unwrap();
      });
      // Race cancellation against the actual wait's registration/check/wait
      // sequence, rather than relying on a sleep to guess when it started.
      let ready_deadline = Instant::now() + Duration::from_secs(2);
      while cancellation.waiters.lock().unwrap().is_empty() {
        assert!(Instant::now() < ready_deadline, "waiter did not register");
        std::hint::spin_loop();
      }
      cancellation.cancel();
      let result = done_rx.recv_timeout(Duration::from_millis(50));
      // Join even on failure so no blocked test thread survives this attempt.
      waiter.join().unwrap();
      let result = result.unwrap_or_else(|error| panic!("cancellation missed the wakeup on attempt {attempt}: {error}"));
      assert!(matches!(result, Err(DriverError::InvalidInput { message }) if message == "test input cancelled"));
    }
  }
}
