//! Work spread over the cores of the machine. The result does not depend on how many there are.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Fewer items are not worth starting threads for.
const FEWEST: usize = 64;
/// How many items a thread takes at a time. They differ much in size.
const PART: usize = 16;

/// Both results, worked on at the same time.
pub fn both<A: Send, B>(one: impl FnOnce() -> A + Send, other: impl FnOnce() -> B) -> (A, B) {
    thread::scope(|scope| {
        let one = scope.spawn(one);
        let other = other();
        (one.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)), other)
    })
}

/// `of` of each number below `count`, in their order.
pub fn map<T: Send>(count: usize, of: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = thread::available_parallelism().map_or(1, usize::from).min(count / PART);
    if count < FEWEST || threads < 2 {
        return (0..count).map(of).collect();
    }
    let next = AtomicUsize::new(0);
    let work = || {
        let mut parts = Vec::new();
        loop {
            let first = next.fetch_add(PART, Ordering::Relaxed);
            if first >= count {
                return parts;
            }
            let part: Vec<T> = (first..count.min(first + PART)).map(&of).collect();
            parts.push((first, part));
        }
    };
    let mut parts: Vec<(usize, Vec<T>)> = thread::scope(|scope| {
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        let join = |thread: thread::ScopedJoinHandle<'_, _>| {
            thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        };
        threads.into_iter().flat_map(join).collect()
    });
    parts.sort_unstable_by_key(|(first, _)| *first);
    parts.into_iter().flat_map(|(_, part)| part).collect()
}

#[cfg(test)]
mod tests {
    use super::{both, map};

    #[test]
    fn both_results_in_their_places() {
        assert_eq!(both(|| 1, || "two"), (1, "two"));
    }

    #[test]
    fn keeps_the_order() {
        for count in [0, 1, 63, 64, 65, 1000] {
            assert_eq!(map(count, |at| at * 3), (0..count).map(|at| at * 3).collect::<Vec<_>>());
        }
    }
}
