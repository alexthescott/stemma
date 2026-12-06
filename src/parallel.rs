use crate::locks::LockOrRecover;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Results come back in item order, whatever the timing.
pub fn map<T: Sync, R: Send>(items: &[T], threads: usize, job: impl Fn(&T) -> R + Sync) -> Vec<R> {
    claim_in_order(items, threads, |_| false, job)
        .into_iter()
        .map(|r| r.expect("nothing asks to stop, so every item ran"))
        .collect()
}

/// Once a job returns `Err` no further item starts; running ones finish, unstarted are `None`.
pub fn try_map<T: Sync, R: Send, E: Send>(
    items: &[T],
    threads: usize,
    job: impl Fn(&T) -> Result<R, E> + Sync,
) -> Vec<Option<Result<R, E>>> {
    claim_in_order(items, threads, Result::is_err, job)
}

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

/// How one attempt in [`retry`] failed.
pub enum Attempt<E> {
    /// The other side or the connection: worth another go.
    Retry(E),
    /// Asking again would fail the same way.
    Stop(E),
}

/// Runs `f` up to `attempts` times, waiting `step` × n after the n-th failure; the last failure
/// is what comes back.
pub fn retry<T, E>(
    attempts: u32,
    step: std::time::Duration,
    mut f: impl FnMut() -> Result<T, Attempt<E>>,
) -> Result<T, E> {
    let mut n = 1;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(Attempt::Stop(e)) => return Err(e),
            Err(Attempt::Retry(e)) if n >= attempts => return Err(e),
            Err(Attempt::Retry(_)) => {
                std::thread::sleep(step * n);
                n += 1;
            }
        }
    }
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
        assert_empty!(map(&Vec::<u8>::new(), 4, |n| *n));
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

    #[test]
    fn retry_stops_at_success_a_stop_or_the_last_attempt() {
        let step = std::time::Duration::ZERO;
        let mut calls = 0;
        let r: Result<u8, &str> = retry(3, step, || {
            calls += 1;
            if calls < 2 {
                Err(Attempt::Retry("flaky"))
            } else {
                Ok(7)
            }
        });
        assert_eq!((r, calls), (Ok(7), 2));

        calls = 0;
        let r: Result<u8, &str> = retry(3, step, || {
            calls += 1;
            Err(Attempt::Stop("refused"))
        });
        assert_eq!((r, calls), (Err("refused"), 1));

        calls = 0;
        let r: Result<u8, String> = retry(3, step, || {
            calls += 1;
            Err(Attempt::Retry(format!("try {calls}")))
        });
        assert_eq!((r, calls), (Err("try 3".to_owned()), 3));
    }
}
