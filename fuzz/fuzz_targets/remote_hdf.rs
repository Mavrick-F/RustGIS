//! Sources that hold only what was asked for, and get what a call says is missing.
use super::hdf::{Error, Result, Source};
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Mutex;

pub struct Remote<'a> {
    pub bytes: &'a Vec<u8>,
    pub listens: bool,
    pub held: Mutex<Vec<bool>>,
    pub told: Mutex<Vec<Range<u64>>>,
}

impl<'a> Remote<'a> {
    pub fn new(bytes: &'a Vec<u8>, listens: bool) -> Self {
        Self { bytes, listens, held: Mutex::new(vec![false; bytes.len()]), told: Mutex::default() }
    }

    fn has(&self, r: &Range<u64>) -> bool {
        let held = self.held.lock().unwrap();
        let end = (r.end as usize).min(held.len());
        held.get((r.start as usize).min(end)..end).is_none_or(|h| h.iter().all(|&h| h))
    }

    /// None when it takes too many round trips. Each must get something new.
    pub fn run<T>(&self, most: usize, step: impl Fn() -> Result<T>) -> Option<Result<T>> {
        for _ in 0..most {
            let (at, len) = match step() {
                Err(Error::Missing { at, len }) => (at, len),
                result => return Some(result),
            };
            let mut ranges = std::mem::take(&mut *self.told.lock().unwrap());
            assert!(len > 0 && at < self.bytes.len() as u64, "nothing is at the missing range {at}+{len}");
            let end = at.saturating_add(len);
            assert!(!self.has(&(at..end)), "missing, but held: {at}+{len}");
            ranges.push(at..end);
            let mut held = self.held.lock().unwrap();
            for r in ranges {
                let end = (r.end as usize).min(held.len());
                let start = (r.start as usize).min(end);
                held[start..end].fill(true);
            }
        }
        None
    }
}

impl Source for Remote<'_> {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        let end = at.checked_add(len as u64).ok_or(Error::Truncated { at })?;
        if end > self.bytes.len() as u64 || self.has(&(at..end)) {
            return self.bytes.read(at, len);
        }
        Err(Error::Missing { at, len: len as u64 })
    }

    fn prepare(&self, ranges: &[Range<u64>]) -> Result<()> {
        let missing: Vec<_> = ranges.iter().filter(|r| self.listens && r.start < r.end && !self.has(r)).cloned().collect();
        let Some(first) = missing.first().cloned() else { return Ok(()) };
        *self.told.lock().unwrap() = missing;
        Err(Error::Missing { at: first.start, len: first.end - first.start })
    }
}
