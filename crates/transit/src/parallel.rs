//! Independent items worked on by several threads, each with state of its own, in their order.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rustgis_data::{Result, progress, threads};

/// `work` on each item, on as many threads as the user allows and `scratch` bytes of state a thread
/// let run together, the results in the items' order: the same as one thread's. Counts each item
/// for the run's progress and stops at Cancel. A thread the system refuses leaves its items to the
/// others.
pub(crate) fn map<T: Sync, S, R: Send>(
    items: &[T],
    scratch: usize,
    state: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, &T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    progress::begin(items.len());
    let affordable = 1 + rustgis_data::memory::thread_scratch() / scratch.max(1);
    let count = threads::for_items(items.len()).min(affordable);
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let probe = progress::current();
    let run = || {
        let _guard = progress::install(probe.clone());
        let mut state = state();
        let mut made = Vec::new();
        while !failed.load(Ordering::Relaxed) {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(i) else { break };
            let r = progress::step(1).and_then(|()| work(&mut state, item));
            if r.is_err() {
                failed.store(true, Ordering::Relaxed);
            }
            made.push((i, r));
        }
        made
    };
    let mut made = if count <= 1 {
        run()
    } else {
        std::thread::scope(|scope| {
            let others: Vec<_> = (1..count).filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, run).ok()).collect();
            let mut made = run();
            for other in others {
                match other.join() {
                    Ok(more) => made.extend(more),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            made
        })
    };
    made.sort_unstable_by_key(|(i, _)| *i);
    made.into_iter().map(|(_, r)| r).collect()
}
