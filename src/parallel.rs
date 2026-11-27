//! Runs slow per-item work, such as one `gh` call per pull request, a few at a time.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Runs `f` over `items` on `n` workers that each take the next unclaimed item,
/// so one slow item holds up only its own worker. Results keep input order, and
/// a panic in `f` becomes an Err for that item alone.
pub fn parallel_map<T, R, F>(items: &[T], n: usize, f: F) -> Vec<Result<R, String>>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let next = AtomicUsize::new(0);
    let mut out: Vec<Option<Result<R, String>>> = items.iter().map(|_| None).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..n.clamp(1, items.len().max(1)))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else {
                            return done;
                        };
                        let r = catch_unwind(AssertUnwindSafe(|| f(item)))
                            .map_err(|p| format!("a worker panicked: {}", panic_text(&p)));
                        done.push((i, r));
                    }
                })
            })
            .collect();
        for w in workers {
            for (i, r) in w.join().unwrap_or_default() {
                out[i] = Some(r);
            }
        }
    });
    out.into_iter()
        .map(|r| r.unwrap_or_else(|| Err("a worker stopped early".to_string())))
        .collect()
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> &str {
    p.downcast_ref::<&str>()
        .copied()
        .or_else(|| p.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn results_keep_input_order() {
        let items: Vec<u64> = (0..20).collect();
        let out = parallel_map(&items, 4, |i| {
            std::thread::sleep(Duration::from_millis(20 - i));
            i * 2
        });
        let got: Vec<u64> = out.into_iter().map(Result::unwrap).collect();
        assert_eq!(got, (0..20).map(|i| i * 2).collect::<Vec<_>>());
    }

    #[test]
    fn a_slow_item_does_not_hold_up_the_others() {
        // With fixed chunks of two, the slow first item would stall the second
        // worker's items too. With a shared queue the other worker drains them.
        let items: Vec<u64> = (0..9).collect();
        let start = Instant::now();
        let out = parallel_map(&items, 2, |&i| {
            let ms = if i == 0 { 1000 } else { 30 };
            std::thread::sleep(Duration::from_millis(ms));
            Instant::now()
        });
        let finished: Vec<Duration> = out.into_iter().map(|r| r.unwrap() - start).collect();
        assert!(finished[0] >= Duration::from_millis(1000));
        // The eight fast items run on the free worker and end before the slow one,
        // which holds on a loaded machine too, where a fixed limit would not.
        assert!(finished[1..].iter().all(|d| *d < finished[0]));
    }

    #[test]
    fn a_panic_becomes_an_error_for_that_item_only() {
        let items = [1, 2, 3];
        let out = parallel_map(&items, 2, |&i| {
            if i == 2 {
                panic!("boom");
            }
            i
        });
        assert_eq!(out[0], Ok(1));
        assert_eq!(out[1], Err("a worker panicked: boom".to_string()));
        assert_eq!(out[2], Ok(3));
    }

    #[test]
    fn no_items_and_zero_workers_are_fine() {
        assert!(parallel_map(&[] as &[u8], 4, |&i| i).is_empty());
        assert_eq!(parallel_map(&[5], 0, |&i| i), vec![Ok(5)]);
    }
}
