//! JPEG 2000 Part 1 (ITU-T T.800) codestreams and JP2 files, decoded a window at a time from the
//! byte ranges the caller holds.

mod source;

pub use source::Source;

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
    /// The caller stopped the work.
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;
