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
