//! One work queue for the places that run independent jobs on a few threads (ingesting files,
//! fetching and sending objects, uploading a folder). Jobs are claimed in order, results come
//! back in item order whatever the timing, and a failure stops new ones from starting.

use crate::locks::LockOrRecover;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Runs `job` over every item on up to `threads` threads; results come back in item order.
pub fn map<T: Sync, R: Send>(items: &[T], threads: usize, job: impl Fn(&T) -> R + Sync) -> Vec<R> {
    claim_in_order(items, threads, |_| false, job)
        .into_iter()
        .map(|r| r.expect("nothing asks to stop, so every item ran"))
        .collect()
}

/// Like [`map`] for jobs that can fail: once one returns `Err`, no further item is started. Jobs
/// already running finish; an item that was never started has `None`.
pub fn try_map<T: Sync, R: Send, E: Send>(
    items: &[T],
    threads: usize,
    job: impl Fn(&T) -> Result<R, E> + Sync,
) -> Vec<Option<Result<R, E>>> {
    claim_in_order(items, threads, Result::is_err, job)
}

/// The queue itself: workers claim the next unclaimed item until none are left or a result
/// satisfies `stop`.
fn claim_in_order<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    stop: impl Fn(&R) -> bool + Sync,
    job: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads.clamp(1, items.len().max(1)) {
            scope.spawn(|| {
                while !stopped.load(Ordering::SeqCst) {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(item) = items.get(i) else { return };
                    let result = job(item);
                    if stop(&result) {
                        stopped.store(true, Ordering::SeqCst);
                    }
                    *slots[i].lock_or_recover() = Some(result);
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|s| {
            s.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_come_back_in_item_order() {
        let items: Vec<u64> = (0..200).collect();
        let out = map(&items, 8, |n| {
            // Earlier items take longer, so completion order is the reverse of item order.
            std::thread::sleep(std::time::Duration::from_micros(200 - n));
            n * 2
        });
        assert_eq!(out, (0..200).map(|n| n * 2).collect::<Vec<_>>());
    }

    #[test]
    fn no_items_and_one_thread_are_fine() {
        assert!(map(&Vec::<u8>::new(), 4, |n| *n).is_empty());
        assert_eq!(map(&[1, 2, 3], 0, |n| n + 1), vec![2, 3, 4]);
    }

    #[test]
    fn an_error_leaves_later_items_unstarted() {
        let items: Vec<u32> = (0..50).collect();
        let started = AtomicUsize::new(0);
        let out = try_map(&items, 1, |n| {
            started.fetch_add(1, Ordering::SeqCst);
            if *n == 3 {
                Err("boom".to_string())
            } else {
                Ok(*n)
            }
        });
        assert_eq!(started.load(Ordering::SeqCst), 4);
        assert_eq!(out[3], Some(Err("boom".to_string())));
        assert!(out[4..].iter().all(Option::is_none));
        assert!(out[..3].iter().all(Option::is_some));
    }

    #[test]
    fn without_errors_every_item_runs() {
        let out = try_map(&[1, 2, 3], 3, |n| Ok::<_, ()>(n * 10));
        let got: Vec<_> = out.into_iter().map(|r| r.unwrap().unwrap()).collect();
        assert_eq!(got, [10, 20, 30]);
    }
}
