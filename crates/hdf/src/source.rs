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

    /// Fills `out` from byte `at` on, as [`Source::read`] does.
    fn read_into(&self, at: u64, out: &mut [u8]) -> Result<()> {
        let bytes = self.read(at, out.len())?;
        if bytes.len() != out.len() {
            return Err(Error::Truncated { at });
        }
        out.copy_from_slice(&bytes);
        Ok(())
    }

    /// Told before a step reads all of `ranges`. A source that fetches can note every range it
    /// doesn't hold, fail with [`Error::Missing`] for the first, and get them all at once; one
    /// that holds everything needs nothing here. A window can be hundreds of rows with little
    /// between them: [`coalesce`] joins those.
    fn prepare(&self, ranges: &[Range<u64>]) -> Result<()> {
        let _ = ranges;
        Ok(())
    }

    /// Whether the file is known to be empty.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

/// Joins ranges to fetch, so that there are fewer: those at most `gap` bytes apart become one, as
/// long as it stays within `most` bytes. Of the bytes between them at most `waste` are fetched in
/// all, spent on the smallest gaps first. They come back in the order of the file, without empty
/// ones or overlaps. Nothing a range asks for is left out, so one over `most` bytes stays whole.
///
/// Where rows are long, a narrow window has far more between its rows than in them. Limit `waste`
/// by what the window needs, such as a few times that or 1 MiB, whichever is more.
///
/// ```
/// # use rustgis_hdf::coalesce;
/// assert_eq!(coalesce(&[500..600, 0..100, 110..200], 50, 1 << 20, 1 << 20), [0..200, 500..600]);
/// ```
pub fn coalesce(ranges: &[Range<u64>], gap: u64, most: u64, waste: u64) -> Vec<Range<u64>> {
    let mut sorted: Vec<Range<u64>> = ranges.iter().filter(|r| r.start < r.end).cloned().collect();
    sorted.sort_unstable_by_key(|r| (r.start, r.end));
    let mut apart: Vec<Range<u64>> = Vec::new();
    for range in sorted {
        match apart.last_mut() {
            Some(last) if range.start < last.end => last.end = last.end.max(range.end),
            _ => apart.push(range),
        }
    }
    let mut gaps: Vec<(u64, usize)> = apart.windows(2).zip(1..).filter_map(|(w, n)| Some((w.last()?.start - w.first()?.end, n))).collect();
    gaps.sort_unstable();
    let mut joined = vec![false; apart.len()];
    let mut left = waste;
    for (between, n) in gaps {
        if between > gap || between > left {
            break;
        }
        left -= between;
        joined.get_mut(n).into_iter().for_each(|j| *j = true);
    }
    let mut out: Vec<Range<u64>> = Vec::new();
    for (range, joined) in apart.into_iter().zip(joined) {
        match out.last_mut() {
            Some(last) if joined && range.end - last.start <= most => last.end = range.end,
            _ => out.push(range),
        }
    }
    out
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

/// A file on this computer, read a range at a time.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct LocalFile {
    file: std::fs::File,
    len: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl LocalFile {
    pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self { file, len })
    }

    /// Fills `out` from byte `at` on, for several threads at once.
    fn fill(&self, out: &mut [u8], at: u64) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(&self.file, out, at)
        }
        #[cfg(windows)]
        {
            let (mut out, mut at) = (out, at);
            while !out.is_empty() {
                let read = std::os::windows::fs::FileExt::seek_read(&self.file, out, at)?;
                if read == 0 {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                out = out.get_mut(read..).unwrap_or_default();
                at += read as u64;
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (out, at);
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Source for LocalFile {
    fn len(&self) -> Option<u64> {
        Some(self.len)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        // Checked before the memory is asked for.
        if at.checked_add(len as u64).is_none_or(|end| end > self.len) {
            return Err(Error::Truncated { at });
        }
        let mut out = crate::zeroed(len)?;
        self.read_into(at, &mut out)?;
        Ok(Cow::Owned(out))
    }

    fn read_into(&self, at: u64, out: &mut [u8]) -> Result<()> {
        self.fill(out, at).map_err(|error| match error.kind() {
            std::io::ErrorKind::UnexpectedEof => Error::Truncated { at },
            _ => Error::Read(format!("the file can't be read: {error}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_ranges_are_joined() {
        let rows: Vec<Range<u64>> = (0..300).map(|n| n * 1000..n * 1000 + 300).collect();
        assert_eq!(coalesce(&rows, 700, u64::MAX, u64::MAX), vec![0..299_300]);
        assert_eq!(coalesce(&rows, 699, u64::MAX, u64::MAX), rows);
        // Ten rows to a request, and none past the limit.
        let joined = coalesce(&rows, 700, 10_000, u64::MAX);
        assert_eq!((joined.len(), &joined[0]), (30, &(0..9300)));
        assert!(joined.iter().all(|r| r.end - r.start <= 10_000));
        // Bytes nobody wants for ten gaps only, the smallest ones first.
        assert_eq!(coalesce(&rows, 700, u64::MAX, 7699).len(), 290);
        assert_eq!(coalesce(&[0..1, 100..101, 110..111], 700, u64::MAX, 50), [0..1, 100..111]);
    }

    #[test]
    fn every_byte_asked_for_is_covered_once() {
        let ranges = [50..60, 0..10, 5..20, 30..30, 55..58, 100..500, 90..95, u64::MAX - 5..u64::MAX];
        for gap in [0, 10, 40, u64::MAX] {
            for most in [0, 25, 1000, u64::MAX] {
                let joined = coalesce(&ranges, gap, most, 60);
                assert!(joined.windows(2).all(|w| w[0].end <= w[1].start), "{joined:?}");
                for range in ranges.iter().filter(|r| !r.is_empty()) {
                    assert_eq!(
                        joined.iter().filter(|j| j.start <= range.start && j.end >= range.end).count(),
                        1,
                        "{range:?} in {joined:?}"
                    );
                }
            }
        }
        assert_eq!(coalesce(&[], 1, 1, 1), []);
    }
}
