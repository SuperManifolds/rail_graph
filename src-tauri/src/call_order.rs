//! Blocking work run one call at a time, in the order the calls came in.
//!
//! Async Tauri commands run on the async runtime, and blocking tasks that
//! wait for one `std::sync::Mutex` take it in no set order. Commands whose
//! order matters (undo, redo, window metadata) queue their work here instead:
//! each call takes a ticket when it is queued, and its blocking task waits
//! until every earlier ticket is done.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tauri::async_runtime::JoinHandle;

/// Runs queued blocking work strictly in queue order.
#[derive(Debug, Default)]
pub struct CallQueue {
    /// The ticket the next queued call takes.
    next_ticket: AtomicU64,
    /// The ticket whose work may run now.
    serving: Mutex<u64>,
    turn: Condvar,
}

/// Holds a call's turn; dropping it, also in a panic, lets the next call run.
struct Turn<'a> {
    queue: &'a CallQueue,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut serving = self
            .queue
            .serving
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *serving += 1;
        self.queue.turn.notify_all();
    }
}

impl CallQueue {
    /// Queue `work` behind every call queued before it and run it in a
    /// blocking task when its turn comes.
    pub fn enqueue<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        let ticket = self.next_ticket.fetch_add(1, Ordering::SeqCst);
        let queue = Arc::clone(self);
        tauri::async_runtime::spawn_blocking(move || {
            let _turn = queue.wait_for(ticket);
            work()
        })
    }

    /// Block until `ticket` is served.
    fn wait_for(&self, ticket: u64) -> Turn<'_> {
        let serving = self.serving.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.turn
                .wait_while(serving, |serving| *serving != ticket)
                .unwrap_or_else(PoisonError::into_inner),
        );
        Turn { queue: self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn queued_calls_run_in_the_order_they_were_queued() {
        let queue = Arc::new(CallQueue::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let (release, released) = mpsc::channel::<()>();
        let (started, first_running) = mpsc::channel::<()>();
        let record = |name: &'static str| {
            let log = Arc::clone(&log);
            move || log.lock().expect("log").push(name)
        };

        // The first call holds its turn until released, as a commit holding
        // the project lock would.
        let undo = record("undo");
        let first = queue.enqueue(move || {
            started.send(()).expect("started");
            released.recv_timeout(WAIT).expect("released");
            undo();
        });
        first_running.recv_timeout(WAIT).expect("first call runs");
        let second = queue.enqueue(record("redo"));
        let third = queue.enqueue(record("save window metadata"));
        std::thread::sleep(Duration::from_millis(50));
        assert!(log.lock().expect("log").is_empty(), "later calls wait");

        release.send(()).expect("release");
        for handle in [first, second, third] {
            tauri::async_runtime::block_on(handle).expect("call finishes");
        }
        assert_eq!(
            *log.lock().expect("log"),
            ["undo", "redo", "save window metadata"]
        );
    }
}
