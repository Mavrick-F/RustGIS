//! Where a file's bytes come from. Nothing in this crate fetches: a read of bytes the caller
//! doesn't hold yet fails with [`Error::Missing`], naming the range to get before trying again.

use std::borrow::Cow;
use std::ops::Range;

use crate::{Error, Result};

/// A file's bytes, all of them or the ranges read so far.
pub trait Source: Sync {
    /// The file's length, when known.
    fn len(&self) -> Option<u64>;

    /// Exactly `len` bytes from `at`: [`Error::Missing`] for bytes not held yet, and
    /// [`Error::Truncated`] past the file's end.
    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>>;

    /// Told before a step reads all of `ranges`. A source that fetches can note every range it
    /// doesn't hold, fail with [`Error::Missing`] for the first, and get them all at once; one
    /// that holds everything needs nothing here.
    fn prepare(&self, ranges: &[Range<u64>]) -> Result<()> {
        let _ = ranges;
        Ok(())
    }

    /// Whether the file is known to be empty.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

impl Source for [u8] {
    fn len(&self) -> Option<u64> {
        Some(<[u8]>::len(self) as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        let start = usize::try_from(at).map_err(|_| Error::Truncated { at })?;
        let end = start.checked_add(len).ok_or(Error::Truncated { at })?;
        self.get(start..end).map(Cow::Borrowed).ok_or(Error::Truncated { at })
    }
}

impl Source for Vec<u8> {
    fn len(&self) -> Option<u64> {
        Source::len(self.as_slice())
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        self.as_slice().read(at, len)
    }
}
