//! The public face: an opened image, what it says about itself, and the windows read from it.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::{Error, Result, Source};

/// One component (band) of the codestream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Component {
    /// Size in samples at full resolution.
    pub width: u32,
    pub height: u32,
    /// Subsampling: one sample every `dx` by `dy` image pixels.
    pub dx: u32,
    pub dy: u32,
    /// Bits a sample.
    pub precision: u8,
    pub signed: bool,
}

/// The colour space a JP2 file declares.
#[derive(Debug, Clone, PartialEq)]
pub enum Colourspace {
    /// Enumerated 16.
    Srgb,
    /// Enumerated 17.
    Grey,
    /// Enumerated 18: the components are Y, Cb, Cr and the caller converts.
    Sycc,
    /// Another enumerated value.
    Enumerated(u32),
    /// An ICC profile.
    Icc(Vec<u8>),
}

/// The `pclr` box: a lookup table with one or more columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    /// Precision and signedness of each column.
    pub columns: Vec<(u8, bool)>,
    /// `entries[i][column]`.
    pub entries: Vec<Vec<i64>>,
}

/// One row of the `cmap` box: the component a channel comes from, and the palette column it goes
/// through (`None`: used as it is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub component: u16,
    pub palette_column: Option<u8>,
}

/// What a channel holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Colour,
    Opacity,
    PremultipliedOpacity,
    Other(u16),
}

/// One row of the `cdef` box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel {
    pub index: u16,
    pub kind: ChannelKind,
    /// 0: the whole image; 1..: that colour of the colour space; 65535: none.
    pub association: u16,
}

/// What the JP2 boxes around the codestream say. All empty for a raw codestream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Boxes {
    /// The GeoJP2 `uuid` box: a small GeoTIFF.
    pub geojp2: Option<Vec<u8>>,
    /// The root GML document of a GMLJP2 `asoc` box.
    pub gmljp2: Option<String>,
    /// Other XML boxes, such as the producer's metadata.
    pub xml: Vec<String>,
    /// The first colour specification this reader knows.
    pub colourspace: Option<Colourspace>,
    pub palette: Option<Palette>,
    pub mapping: Vec<Mapping>,
    pub channels: Vec<Channel>,
}

/// The window to read, in full-resolution image pixels from the image's upper left corner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Halve the resolution this many times, up to [`Image::levels`].
    pub reduce: u8,
    /// The components wanted, in this order; all when `None`.
    pub components: Option<Vec<usize>>,
    /// Decode only this many quality layers.
    pub layers: Option<u16>,
}

/// How to run a decode.
#[derive(Debug, Clone, Copy)]
pub struct Control<'a> {
    /// Threads to use at most; the result is the same for any number.
    pub threads: usize,
    /// Set it to stop with [`Error::Cancelled`].
    pub cancel: Option<&'a AtomicBool>,
}

impl Default for Control<'_> {
    fn default() -> Self {
        Self { threads: 1, cancel: None }
    }
}

/// One component's samples, row by row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub data: Vec<i32>,
}

/// A decoded window, on the reduced grid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decoded {
    /// The window's upper left corner and size on the image reduced `reduce` times.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// One plane a requested component, after the inverse colour transform, level shift and
    /// clamping. A subsampled component's plane is smaller than the window.
    pub planes: Vec<Plane>,
    /// What was missing or damaged in the data this window needed, and filled with what could be
    /// decoded.
    pub notes: Vec<String>,
}

/// What a window still needs from the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Need {
    /// Ranges to fetch, sorted and apart. All can be fetched at once.
    pub ranges: Vec<Range<u64>>,
    /// Whether these are all: when false, headers are among them and calling again names more.
    pub complete: bool,
}

/// An opened image: the main header and the JP2 boxes, plus a bounded cache of tile headers that
/// every clone shares.
#[derive(Clone)]
pub struct Image {
    inner: Arc<Inner>,
}

struct Inner {
    width: u32,
    height: u32,
    components: Vec<Component>,
    levels: u8,
    tile_size: (u32, u32),
    boxes: Boxes,
    notes: Vec<String>,
}

impl Image {
    /// Reads the JP2 boxes and the codestream's main header, not the tiles.
    pub fn open(_src: &dyn Source) -> Result<Image> {
        Err(Error::Unsupported("not finished".into()))
    }

    /// Width in full-resolution pixels.
    pub fn width(&self) -> u32 {
        self.inner.width
    }

    pub fn height(&self) -> u32 {
        self.inner.height
    }

    pub fn components(&self) -> &[Component] {
        &self.inner.components
    }

    /// The largest usable [`Request::reduce`].
    pub fn levels(&self) -> u8 {
        self.inner.levels
    }

    pub fn tile_size(&self) -> (u32, u32) {
        self.inner.tile_size
    }

    pub fn boxes(&self) -> &Boxes {
        &self.inner.boxes
    }

    /// What was assumed or skipped opening the file.
    pub fn notes(&self) -> &[String] {
        &self.inner.notes
    }

    /// The byte ranges [`Image::decode`] reads for this window. [`Error::Missing`] while headers
    /// are still needed.
    pub fn plan(&self, _src: &dyn Source, _request: &Request) -> Result<Vec<Range<u64>>> {
        Err(Error::Unsupported("not finished".into()))
    }

    /// The ranges to fetch next for this window, all at once: fetch them and call again until
    /// [`Need::complete`]. Takes fewer round trips than [`Image::plan`] when the window touches
    /// many tiles.
    pub fn probe(&self, _src: &dyn Source, _request: &Request) -> Result<Need> {
        Err(Error::Unsupported("not finished".into()))
    }

    /// Decodes a window.
    pub fn decode(&self, _src: &dyn Source, _request: &Request, _control: &Control<'_>) -> Result<Decoded> {
        Err(Error::Unsupported("not finished".into()))
    }
}
