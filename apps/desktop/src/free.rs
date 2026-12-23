//! Frees the rows of closed results on a thread of its own: a million rows of four columns take
//! 125–135 ms to free in the release build, too long for the main thread. A buffer waits here until
//! this holds its last reference, since the grid, the slot and the engine let go of theirs a little
//! later.

use std::any::Any;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub type Held = Arc<dyn Any + Send + Sync>;

const SWEEP: Duration = Duration::from_millis(20);
/// A reference kept longer than this (an open result the engine is still closing) is let go, and
/// the memory is freed wherever that reference ends.
const WAIT: Duration = Duration::from_secs(10);

static SENDER: OnceLock<Option<Sender<Held>>> = OnceLock::new();

/// Lets go of `held` on the freeing thread, once nothing else holds it.
pub fn later(held: Held) {
    let sender = SENDER.get_or_init(start);
    if let Some(sender) = sender {
        let _ = sender.send(held);
    }
}

fn start() -> Option<Sender<Held>> {
    let (sender, receiver) = mpsc::channel();
    match thread::Builder::new()
        .name("qd-free".into())
        .spawn(move || run(receiver))
    {
        Ok(_) => Some(sender),
        Err(error) => {
            tracing::error!("cannot start the freeing thread: {error}");
            None
        }
    }
}

fn run(receiver: Receiver<Held>) {
    let mut pending = Pending::default();
    loop {
        let received = if pending.is_empty() {
            receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            receiver.recv_timeout(SWEEP)
        };
        match received {
            Ok(held) => pending.add(held, Instant::now()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        pending.sweep(Instant::now());
    }
}

struct Pending<T: ?Sized> {
    items: Vec<(Arc<T>, Instant)>,
}

impl<T: ?Sized> Default for Pending<T> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

impl<T: ?Sized> Pending<T> {
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn add(&mut self, item: Arc<T>, now: Instant) {
        self.items.push((item, now));
    }

    /// Lets go of what only this holds, and of what waited too long.
    fn sweep(&mut self, now: Instant) {
        self.items.retain(|(item, since)| {
            Arc::strong_count(item) > 1 && now.duration_since(*since) < WAIT
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Counted(Arc<AtomicUsize>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counted() -> (Arc<Counted>, Arc<AtomicUsize>) {
        let drops = Arc::new(AtomicUsize::new(0));
        (Arc::new(Counted(drops.clone())), drops)
    }

    #[test]
    fn freed_once_the_others_let_go() {
        let start = Instant::now();
        let (item, drops) = counted();
        let mut pending = Pending::default();
        pending.add(item.clone(), start);
        pending.sweep(start + SWEEP);
        assert!(!pending.is_empty());
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        drop(item);
        pending.sweep(start + SWEEP * 2);
        assert!(pending.is_empty());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn let_go_after_the_wait_without_freeing_what_others_hold() {
        let start = Instant::now();
        let (item, drops) = counted();
        let mut pending = Pending::default();
        pending.add(item.clone(), start);
        pending.sweep(start + WAIT);
        assert!(pending.is_empty());
        assert_eq!(Arc::strong_count(&item), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn each_item_waits_for_its_own_references() {
        let start = Instant::now();
        let (kept, kept_drops) = counted();
        let (gone, gone_drops) = counted();
        let mut pending = Pending::default();
        pending.add(kept.clone(), start);
        pending.add(gone, start + SWEEP);
        pending.sweep(start + SWEEP * 2);
        assert_eq!(gone_drops.load(Ordering::SeqCst), 1);
        assert_eq!(kept_drops.load(Ordering::SeqCst), 0);
        assert!(!pending.is_empty());
    }

    /// The memory goes on the freeing thread, after the caller's own reference.
    #[test]
    fn freed_on_its_own_thread() {
        struct Where(Arc<Mutex<Option<String>>>);
        impl Drop for Where {
            fn drop(&mut self) {
                *self.0.lock().unwrap() = thread::current().name().map(str::to_owned);
            }
        }
        let freed_on = Arc::new(Mutex::new(None));
        let item = Arc::new(Where(freed_on.clone()));
        later(item.clone());
        thread::sleep(SWEEP * 3);
        assert_eq!(*freed_on.lock().unwrap(), None);

        drop(item);
        let deadline = Instant::now() + Duration::from_secs(5);
        while freed_on.lock().unwrap().is_none() {
            assert!(Instant::now() < deadline, "not freed");
            thread::sleep(SWEEP);
        }
        assert_eq!(freed_on.lock().unwrap().as_deref(), Some("qd-free"));
    }
}
