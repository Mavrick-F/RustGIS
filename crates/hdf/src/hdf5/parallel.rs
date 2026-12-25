//! Decoding chunks on several threads.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::thread::{Builder, scope};

use crate::{Error, Result};

/// Decodes `items` on up to `threads` threads and hands each result to `done` here, in any order.
/// An error ends the work; of several, the one of the first item is returned.
pub(crate) fn each<'s, T: Sync>(
    items: &'s [T],
    threads: usize,
    decode: &(dyn Fn(&'s T) -> Result<Cow<'s, [u8]>> + Sync),
    mut done: impl FnMut(usize, &[u8]),
) -> Result<()> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let work = || {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let n = next.fetch_add(1, Ordering::Relaxed);
        items.get(n).map(|item| (n, decode(item)))
    };
    let mut failed: Option<(usize, Error)> = None;
    let mut take = |(n, result): (usize, Result<Cow<'_, [u8]>>)| match result {
        Ok(bytes) => done(n, &bytes),
        Err(error) => {
            stop.store(true, Ordering::Relaxed);
            if failed.as_ref().is_none_or(|(first, _)| n < *first) {
                failed = Some((n, error));
            }
        }
    };
    scope(|scope| {
        let (sender, results) = sync_channel(threads);
        let mut started = 0;
        for _ in 0..threads.min(items.len()) {
            let (sender, work) = (sender.clone(), &work);
            let run = move || {
                while let Some(result) = work() {
                    if sender.send(result).is_err() {
                        break;
                    }
                }
            };
            // A thread the system refuses leaves its work to the others.
            started += usize::from(Builder::new().spawn_scoped(scope, run).is_ok());
        }
        drop(sender);
        if started > 0 {
            results.into_iter().for_each(&mut take);
        } else {
            while let Some(result) = work() {
                take(result);
            }
        }
    });
    match failed {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}
