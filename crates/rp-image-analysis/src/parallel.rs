//! Work over many stars on all but one of the host's cores, one such
//! piece of work in a process at a time.
//!
//! A star's aperture measurement and its Gaussian fit read no other
//! star's, so from [`MANY_STARS`] stars they run on a thread for each of
//! the host's cores but one, the results in the stars' order and the
//! same as working through them one after another. Every such piece of
//! work in the process takes one turn ([`each`]), so measurements that
//! overlap — a frame's and a focus sweep's — share those cores instead
//! of each taking them. See `docs/services/rp.md` (`measure_basic`
//! algorithm step 9, and `measure_stars` step 2).

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// The number of stars from which a measurement works on all but one of
/// the host's cores, and looks hot pixels up in a bitmap of the frame.
///
/// A guider's handful of stars stays on one thread, where a bitmap of the
/// whole frame would cost more to build than the lookups it saves. The
/// core left over keeps the guider, the camera services and the rest of
/// the rig's processes running while a large measurement fills the
/// others.
pub const MANY_STARS: usize = 64;

/// How many stars a thread takes from the shared queue at a time.
const CHUNK: usize = 16;

/// The turn to work on many threads, which one piece of work in the
/// process holds at a time: measurements that overlap share the host's
/// cores but one instead of each taking them.
static MANY_THREADS: Mutex<()> = Mutex::new(());

/// `work` applied to each of `items`, the results in their order.
///
/// From [`MANY_STARS`] items on, a thread for each of the host's cores
/// but one takes [`CHUNK`] items at a time from a shared queue, the
/// calling thread among them; below it, or on a host of two cores or
/// fewer, the calling thread works through them alone. The threads run
/// in the process's turn, so work that would run them while other work
/// does waits for it to finish. An item a thread could not deliver, one
/// that failed to start or stopped, is worked on the calling thread
/// afterwards, so every item has its result.
pub fn each<I: Sync, R: Send>(items: &[I], work: impl Fn(&I) -> R + Sync) -> Vec<R> {
    each_with(items, |item, &mut (): &mut ()| work(item))
}

/// [`each`], each thread with its own `S`, started from its default and
/// handed to every item that thread works on.
pub(crate) fn each_with<I: Sync, S: Default, R: Send>(
    items: &[I],
    work: impl Fn(&I, &mut S) -> R + Sync,
) -> Vec<R> {
    let threads = if items.len() < MANY_STARS {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, NonZeroUsize::get)
            .saturating_sub(1)
    };
    let delivered: Vec<(usize, R)> = if threads > 1 {
        let next = AtomicUsize::new(0);
        let take = || {
            let mut state = S::default();
            let mut done = Vec::new();
            loop {
                let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                let chunk = items.get(start..).unwrap_or_default();
                if chunk.is_empty() {
                    return done;
                }
                for (offset, item) in chunk.iter().take(CHUNK).enumerate() {
                    done.push((start.saturating_add(offset), work(item, &mut state)));
                }
            }
        };
        in_turn(|| {
            std::thread::scope(|scope| {
                let helpers: Vec<_> = (1..threads)
                    .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, take).ok())
                    .collect();
                let mut all = take();
                for helper in helpers {
                    if let Ok(done) = helper.join() {
                        all.extend(done);
                    }
                }
                all
            })
        })
    } else {
        Vec::new()
    };
    complete(items, delivered, work)
}

/// Run `f` while holding the process's turn to work on many threads
/// ([`MANY_THREADS`]), waiting for the work that holds it. Work that
/// panicked while holding it leaves it free.
fn in_turn<R>(f: impl FnOnce() -> R) -> R {
    let turn = MANY_THREADS.lock().unwrap_or_else(PoisonError::into_inner);
    let result = f();
    drop(turn);
    result
}

/// The result of each of `items` in their order: the one `delivered`
/// holds for its index, else `work`'s on the calling thread.
fn complete<I, S: Default, R>(
    items: &[I],
    mut delivered: Vec<(usize, R)>,
    work: impl Fn(&I, &mut S) -> R,
) -> Vec<R> {
    delivered.sort_unstable_by_key(|&(index, _)| index);
    let mut delivered = delivered.into_iter().peekable();
    let mut state = S::default();
    items
        .iter()
        .enumerate()
        .map(
            |(index, item)| match delivered.next_if(|&(i, _)| i == index) {
                Some((_, result)) => result,
                None => work(item, &mut state),
            },
        )
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn each_keeps_the_order_of_its_items() {
        let items: Vec<usize> = (0..1000).collect();
        let got = each(&items, |&i| i * 3);
        assert_eq!(got, items.iter().map(|&i| i * 3).collect::<Vec<_>>());
    }

    #[test]
    fn fewer_items_than_many_stars_are_worked_on_the_calling_thread() {
        let items: Vec<usize> = (0..MANY_STARS - 1).collect();
        let caller = std::thread::current().id();
        let got = each(&items, |&i| (i, std::thread::current().id()));
        assert!(got.iter().all(|&(_, thread)| thread == caller));
        assert_eq!(got.into_iter().map(|(i, _)| i).collect::<Vec<_>>(), items);
    }

    #[test]
    fn each_thread_keeps_its_own_state_across_its_items() {
        // Each thread counts the items it worked on; every count a thread
        // reported is one more than its previous, and the counts sum to
        // the items.
        let items: Vec<usize> = (0..500).collect();
        let got = each_with(&items, |&i, seen: &mut usize| {
            *seen += 1;
            (i, std::thread::current().id(), *seen)
        });
        let mut last: std::collections::HashMap<std::thread::ThreadId, usize> =
            std::collections::HashMap::new();
        for &(_, thread, seen) in &got {
            let previous = last.insert(thread, seen).unwrap_or(0);
            assert!(seen > previous, "{thread:?}: {previous} then {seen}");
        }
        assert_eq!(last.values().sum::<usize>(), items.len());
        assert_eq!(got.iter().map(|&(i, _, _)| i).collect::<Vec<_>>(), items);
    }

    #[test]
    fn work_on_many_threads_takes_its_turns_one_at_a_time() {
        // Four callers, each holding its turn a while: at no moment do two
        // hold it at once.
        let inside = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..5 {
                        in_turn(|| {
                            let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                            most.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            inside.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn work_that_panicked_in_its_turn_leaves_the_turn_free() {
        let panicked = std::panic::catch_unwind(|| in_turn(|| panic!("in the turn")));
        assert!(panicked.is_err());
        assert_eq!(in_turn(|| 7), 7);
    }

    #[test]
    fn an_item_no_thread_delivered_is_worked_on_the_calling_thread() {
        let items = [10, 20, 30, 40];
        let got = complete(&items, vec![(2, 300), (0, 100)], |&i, &mut (): &mut ()| {
            i * 10 + 1
        });
        assert_eq!(got, vec![100, 201, 300, 401]);
    }
}
