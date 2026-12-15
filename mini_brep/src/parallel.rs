//! Spreading independent work over the processor's cores, without changing
//! its result: output comes back in input order.

use std::num::NonZero;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

fn cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, NonZero::get).min(8))
}

/// `f(index, item)` for every item. Starting threads takes a fraction of a
/// millisecond, so say how many of the items are slow (a millisecond or so):
/// with fewer than two, all are done on the spot.
pub(crate) fn par_map<T: Sync, R: Send>(items: &[T], slow: usize, f: impl Fn(usize, &T) -> R + Sync) -> Vec<R> {
    let threads = cores().min(items.len()).min(slow);
    if threads < 2 {
        return items.iter().enumerate().map(|(i, x)| f(i, x)).collect();
    }
    // Threads take the next item when free: some items take far longer.
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(x) = items.get(i) else { return done };
            done.push((i, f(i, x)));
        }
    };
    let mut all = std::thread::scope(|s| {
        let others: Vec<_> = (1..threads).map(|_| s.spawn(work)).collect();
        let mut all = work();
        for t in others {
            all.extend(t.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        }
        all
    });
    all.sort_by_key(|(i, _)| *i);
    all.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_their_order() {
        for n in [0, 1, 7, 8, 1000] {
            let items: Vec<usize> = (0..n).collect();
            for slow in [0, 1, 3, n] {
                assert_eq!(par_map(&items, slow, |i, x| (i, x * x)), items.iter().map(|x| (*x, x * x)).collect::<Vec<_>>());
            }
        }
    }
}
