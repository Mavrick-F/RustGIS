//! JPEG 2000 Part 1 (ITU-T T.800 | ISO/IEC 15444-1) codestreams and JP2 files, decoded a window
//! at a time from the byte ranges the caller holds.
//!
//! Nothing here fetches. Every call takes a [`Source`]; when bytes it needs aren't held it returns
//! [`Error::Missing`], the caller gets that range and calls again. [`Image::probe`] names all the
//! ranges that can be fetched at once, so a remote window takes few round trips.
//!
//! An [`Image`] is cheap to clone, `Send` and `Sync`: windows decode from several threads at once
//! through `&self`, and share one bounded cache of tile headers.

mod block;
mod boxes;
mod decode;
mod geometry;
mod header;
mod image;
mod index;
mod mq;
mod packet;
mod progression;
mod read;
mod source;
mod tile;
mod wavelet;

pub use image::{Boxes, Channel, ChannelKind, Colourspace, Component, Control, Decoded, Image, Mapping, Need, Palette, Plane, Request};
pub use source::Source;

/// What can go wrong reading a file.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    /// Bytes the source doesn't hold yet: get at least this range, then call again. Near the end
    /// of a file whose length isn't known the range can pass it: get what there is.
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
