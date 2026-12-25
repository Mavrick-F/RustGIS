//! HDF5, NetCDF-4, classic NetCDF and HDF4 files, read in place from the byte ranges the caller holds.

use std::sync::atomic::{AtomicBool, Ordering};

pub mod classic;
pub mod eos;
pub mod filters;
mod hdf4;
pub mod hdf5;
pub mod netcdf;
mod source;

#[cfg(not(target_arch = "wasm32"))]
pub use source::LocalFile;
pub use source::{Source, coalesce};

/// What can go wrong reading a file.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    /// Bytes the source doesn't hold yet: get at least this range, then call again.
    #[error("bytes {at} to {} have not been read yet", at.saturating_add(*len))]
    Missing { at: u64, len: u64 },
    /// The file ends before what it says it holds.
    #[error("the file ends early (at byte {at})")]
    Truncated { at: u64 },
    /// The file breaks its format's rules.
    #[error("{0}")]
    Format(String),
    /// A part of the format this reader doesn't read.
    #[error("{0}")]
    Unsupported(String),
    /// Reading it would pass a size limit.
    #[error("{0}")]
    TooLarge(String),
    /// The system couldn't read the file.
    #[error("{0}")]
    Read(String),
    /// The caller stopped the work.
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

/// How a read of values runs.
#[derive(Debug, Clone, Copy)]
pub struct Control<'a> {
    /// Threads to decode chunks on; the values are the same for any number. The browser always
    /// uses one.
    pub threads: usize,
    /// Set to true to stop the read with [`Error::Cancelled`].
    pub cancel: Option<&'a AtomicBool>,
    /// The most bytes one read may produce, and the largest chunk it may decode: 1 GiB unless set.
    /// Larger datasets are read in parts, such as those of [`hdf5::Dataset::pieces`].
    pub max_bytes: u64,
}

impl Default for Control<'_> {
    fn default() -> Self {
        Self { threads: 1, cancel: None, max_bytes: 1 << 30 }
    }
}

impl Control<'_> {
    pub(crate) fn check(&self) -> Result<()> {
        match self.cancel {
            Some(flag) if flag.load(Ordering::Relaxed) => Err(Error::Cancelled),
            _ => Ok(()),
        }
    }
}

pub(crate) fn format_error<T>(text: impl Into<String>) -> Result<T> {
    Err(Error::Format(text.into()))
}

/// `len` zero bytes, or an error when the memory isn't there.
pub(crate) fn zeroed(len: usize) -> Result<Vec<u8>> {
    // `vec!` gets memory the system already zeroed, but aborts when there is none.
    let mut probe = Vec::<u8>::new();
    probe.try_reserve_exact(len).map_err(|_| Error::TooLarge(format!("no memory for {len} bytes")))?;
    drop(probe);
    Ok(vec![0; len])
}

/// The items in a `Vec`, or an error when the memory isn't there.
pub(crate) fn collect<T>(items: impl ExactSizeIterator<Item = T>) -> Result<Vec<T>> {
    let mut out = Vec::new();
    let len = items.len();
    out.try_reserve_exact(len).map_err(|_| Error::TooLarge(format!("no memory for {len} values")))?;
    out.extend(items);
    Ok(out)
}
