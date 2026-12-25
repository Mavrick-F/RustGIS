//! Stopping the scripts of a run nobody waits for any more: a cancelled run's, which
//! [`crate::progress`] tells, and those of a map frame that is out of date, whose renderer has a
//! flag of its own and tells it here.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    static FLAG: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Makes `flag` stop the scripts run on this thread until the guard is dropped, which puts back
/// the one before.
pub fn stop_when(flag: Arc<AtomicBool>) -> Stopping {
    Stopping(FLAG.with(|f| f.replace(Some(flag))))
}

/// Puts back the flag before when dropped (see [`stop_when`]).
pub struct Stopping(Option<Arc<AtomicBool>>);

impl Drop for Stopping {
    fn drop(&mut self) {
        let before = self.0.take();
        // Never during the thread's teardown.
        let _ = FLAG.try_with(|f| f.replace(before));
    }
}

/// Whether the scripts of this thread are stopped: they give an error, so that what a walk over
/// many features found with them isn't to be kept for the next.
pub fn stopped() -> bool {
    crate::progress::check().is_err() || FLAG.with(|f| f.borrow().as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)))
}
