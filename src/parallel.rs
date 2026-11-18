//! One work queue for the places that run independent jobs on a few threads (ingesting files,
//! fetching and sending objects, uploading a folder). Jobs are claimed in order, results come
//! back in item order whatever the timing, and a job can ask for no new ones to start.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Runs `job(index, item)` over `items` on up to `threads` threads and returns one slot per item,
/// in item order. Once `stop(&result)` is true for any result, no further item is started; jobs
/// already running finish, and an item that was never started has `None`. Without a stop
/// condition (`|_| false`) every slot is `Some`.
pub fn run<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    stop: impl Fn(&R) -> bool + Sync,
    job: impl Fn(usize, &T) -> R + Sync,
) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads.clamp(1, items.len().max(1)) {
            scope.spawn(|| loop {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(item) = items.get(i) else { return };
                let result = job(i, item);
                if stop(&result) {
                    stopped.store(true, Ordering::SeqCst);
                }
                *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            });
        }
    });
    slots
        .into_iter()
        .map(|s| s.into_inner().unwrap_or_else(|e| e.into_inner()))
        .collect()
}

/// [`run`] for jobs that must all run: results in item order, nothing skipped.
pub fn map<T: Sync, R: Send>(items: &[T], threads: usize, job: impl Fn(&T) -> R + Sync) -> Vec<R> {
    run(items, threads, |_| false, |_, item| job(item))
        .into_iter()
        .map(|r| r.expect("no stop condition, so every item ran"))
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
    fn a_stop_leaves_later_items_unstarted() {
        let items: Vec<u32> = (0..50).collect();
        let started = AtomicUsize::new(0);
        let out = run(
            &items,
            1,
            |r: &Result<u32, String>| r.is_err(),
            |_, n| {
                started.fetch_add(1, Ordering::SeqCst);
                if *n == 3 {
                    Err("boom".to_string())
                } else {
                    Ok(*n)
                }
            },
        );
        assert_eq!(started.load(Ordering::SeqCst), 4);
        assert_eq!(out[3], Some(Err("boom".to_string())));
        assert!(out[4..].iter().all(Option::is_none));
        assert!(out[..3].iter().all(Option::is_some));
    }

    #[test]
    fn the_index_matches_the_item() {
        let items = ["a", "b", "c"];
        let out = run(&items, 3, |_: &String| false, |i, s| format!("{i}{s}"));
        let got: Vec<_> = out.into_iter().map(Option::unwrap).collect();
        assert_eq!(got, ["0a", "1b", "2c"]);
    }
}
