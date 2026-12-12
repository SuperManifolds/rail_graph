//! Work split across CPU cores in numbered pieces whose outputs are handed
//! on in number order, so the result is the same as doing them one by one.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Fewest journeys worth splitting across threads; below this the thread
/// start-up costs more than the checks.
pub(super) const MIN_PARALLEL_JOURNEYS: usize = 512;
/// Pieces per thread, so a thread that finishes early takes another and a
/// stop at the cap wastes little work.
pub(super) const PIECES_PER_THREAD: usize = 16;
/// Most finished pieces waiting to be handed on, per thread, so a slow
/// piece does not let the others pile up their outputs.
const WAITING_PER_THREAD: usize = 4;

/// Threads to check `journeys` journeys on: every core for a large run,
/// one for a small one.
pub(super) fn threads_for(journeys: usize) -> usize {
    if journeys < MIN_PARALLEL_JOURNEYS {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// What the workers and the handing-on thread share.
struct Shared<T> {
    /// The next piece to start.
    next: usize,
    /// Pieces handed on so far.
    handed_on: usize,
    /// Set when the handing-on thread wants no more pieces, or a worker
    /// panicked.
    stopped: bool,
    /// A worker panicked; its piece never arrives.
    panicked: bool,
    /// Finished pieces not yet handed on, by number.
    done: BTreeMap<usize, T>,
}

struct Board<T> {
    shared: Mutex<Shared<T>>,
    changed: Condvar,
    pieces: usize,
    most_waiting: usize,
}

impl<T> Board<T> {
    fn lock(&self) -> MutexGuard<'_, Shared<T>> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, Shared<T>>) -> MutexGuard<'a, Shared<T>> {
        self.changed
            .wait(guard)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The next piece to work on, waiting while too many finished ones wait
    /// to be handed on; `None` when there are no more or work stopped.
    fn claim(&self) -> Option<usize> {
        let mut shared = self.lock();
        while !shared.stopped
            && shared.next < self.pieces
            && shared.next >= shared.handed_on + self.most_waiting
        {
            shared = self.wait(shared);
        }
        if shared.stopped || shared.next >= self.pieces {
            return None;
        }
        shared.next += 1;
        Some(shared.next - 1)
    }

    fn finish(&self, piece: usize, output: T) {
        self.lock().done.insert(piece, output);
        self.changed.notify_all();
    }

    /// The output of `piece` once it is done; `None` when a worker panicked.
    fn take(&self, piece: usize) -> Option<T> {
        let mut shared = self.lock();
        loop {
            if let Some(output) = shared.done.remove(&piece) {
                return Some(output);
            }
            if shared.panicked {
                return None;
            }
            shared = self.wait(shared);
        }
    }

    /// Record that `pieces` have been handed on, stopping the workers when
    /// `stop` is set.
    fn handed_on(&self, pieces: usize, stop: bool) {
        let mut shared = self.lock();
        shared.handed_on = pieces;
        shared.stopped |= stop;
        self.changed.notify_all();
    }
}

/// Tells the handing-on thread when a worker panics, so it stops waiting
/// for a piece that never arrives.
struct PanicAlarm<'a, T>(&'a Board<T>);

impl<T> Drop for PanicAlarm<'_, T> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut shared = self.0.lock();
            shared.panicked = true;
            shared.stopped = true;
            self.0.changed.notify_all();
        }
    }
}

fn run_worker<T>(board: &Board<T>, work: &impl Fn(usize) -> T) {
    let alarm = PanicAlarm(board);
    while let Some(piece) = board.claim() {
        board.finish(piece, work(piece));
    }
    drop(alarm);
}

/// Run `work` on pieces `0..pieces` on `threads` threads and hand each
/// output to `consume` in piece order. `consume` stops the run by returning
/// `Break`; pieces after that one are not started or are dropped.
pub(super) fn in_order<T: Send>(
    pieces: usize,
    threads: usize,
    work: impl Fn(usize) -> T + Sync,
    mut consume: impl FnMut(T) -> ControlFlow<()>,
) {
    let board = Board {
        shared: Mutex::new(Shared {
            next: 0,
            handed_on: 0,
            stopped: false,
            panicked: false,
            done: BTreeMap::new(),
        }),
        changed: Condvar::new(),
        pieces,
        most_waiting: threads * WAITING_PER_THREAD,
    };
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| run_worker(&board, &work));
        }
        for piece in 0..pieces {
            let Some(output) = board.take(piece) else {
                return;
            };
            let stop = consume(output).is_break();
            board.handed_on(piece + 1, stop);
            if stop {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_arrive_in_piece_order_whatever_order_they_finish_in() {
        let mut seen = Vec::new();
        // Early pieces take longest, so later ones finish first.
        in_order(
            64,
            8,
            |piece| {
                std::thread::sleep(std::time::Duration::from_micros(
                    u64::try_from(64 - piece).unwrap_or(0) * 50,
                ));
                piece
            },
            |piece| {
                seen.push(piece);
                ControlFlow::Continue(())
            },
        );
        assert_eq!(seen, (0..64).collect::<Vec<_>>());
    }

    #[test]
    fn a_break_stops_the_run_at_its_piece() {
        let mut seen = Vec::new();
        in_order(
            1000,
            4,
            |piece| piece,
            |piece| {
                seen.push(piece);
                if piece == 10 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );
        assert_eq!(seen, (0..=10).collect::<Vec<_>>());
    }

    #[test]
    #[should_panic(expected = "a scoped thread panicked")]
    fn a_panicking_piece_ends_the_run_with_its_panic() {
        in_order(
            16,
            4,
            |piece| assert!(piece != 3, "piece 3 failed"),
            |()| ControlFlow::Continue(()),
        );
    }
}
