use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

#[derive(Debug)]
struct FakeNode {
  alive: AtomicBool,
}

impl NodeConsumer for FakeNode {
  fn is_alive(&self) -> bool {
    self.alive.load(Ordering::SeqCst)
  }
}

#[test]
fn node_pool_reuses_a_connected_consumer_for_repeated_captures() {
  let mut pool = NodePool::<FakeNode>::default();
  let opens = AtomicUsize::new(0);
  let open = || {
    opens.fetch_add(1, Ordering::SeqCst);
    Ok(Arc::new(FakeNode {
      alive: AtomicBool::new(true),
    }))
  };

  let first = pool.get_or_open(7, open).expect("first open");
  let second = pool.get_or_open(7, open).expect("reuse");

  assert_eq!(opens.load(Ordering::SeqCst), 1);
  assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn node_pool_reopens_a_consumer_whose_worker_stopped() {
  let mut pool = NodePool::<FakeNode>::default();
  let first = pool
    .get_or_open(7, || {
      Ok(Arc::new(FakeNode {
        alive: AtomicBool::new(true),
      }))
    })
    .expect("first open");
  first.alive.store(false, Ordering::SeqCst);

  let second = pool
    .get_or_open(7, || {
      Ok(Arc::new(FakeNode {
        alive: AtomicBool::new(true),
      }))
    })
    .expect("reopen");

  assert!(!Arc::ptr_eq(&first, &second), "a stopped consumer is replaced");
}

#[test]
fn node_pool_keeps_no_consumer_when_open_fails() {
  let mut pool = NodePool::<FakeNode>::default();

  let error = pool.get_or_open(7, || Err(backend("portal remote failed"))).expect_err("open fails");

  assert!(error.to_string().contains("portal remote failed"));
  assert!(pool.nodes.is_empty());
}
