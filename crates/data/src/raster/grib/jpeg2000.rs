//! GRIB2's JPEG 2000 packing (data representation template 5.40, data template 7.40): section 7 is
//! a JPEG 2000 codestream (ISO/IEC 15444-1) of one component, whose samples are the packed values
//! X. [`rustgis_jpeg2000`] decodes it.
//!
//! The samples, row after row, are the field's values in scanning order. The image has the grid's
//! sides, or others where a producer had fewer values than points (a bitmap) or wrote them as one
//! row: only the number of samples has to be the number of values.

use super::Skip;
use rustgis_jpeg2000::{Control, Error, Image, Request, Source};
use std::borrow::Cow;

/// The template's number, and the one files had before the template was WMO's.
pub(super) const TEMPLATES: [u32; 2] = [40, 40000];

/// The most samples decoded at once, about: Cancel is looked at between two such strips, and no
/// more of the packed values than one is held beside the field. A codestream's code-blocks on a
/// strip's edge are decoded for both, so strips are large.
const STRIP: usize = 8 << 20;

/// A strip's rows are a multiple of this: the rows of the image a code-block of the finest level
/// covers, as encoders cut them unless told otherwise.
const ROWS: usize = 128;

/// The samples worth a thread of their own.
const PER_THREAD: usize = 1 << 16;

/// The data section, as the decoder reads it.
struct Section<'a>(&'a [u8]);

impl Source for Section<'_> {
    fn len(&self) -> Option<u64> {
        Source::len(self.0)
    }

    fn read(&self, at: u64, len: usize) -> rustgis_jpeg2000::Result<Cow<'_, [u8]>> {
        self.0.read(at, len)
    }
}

fn skip(e: Error) -> Skip {
    match e {
        Error::Cancelled => Skip::Cancelled,
        Error::TooLarge(_) => Skip::TooLarge,
        Error::Unsupported(why) => Skip::Other(format!("GRIB2 JPEG 2000 packing (template 5.40) where {why}")),
        e => Skip::Damaged(format!("JPEG 2000 data: {e}")),
    }
}

/// The packed values of a codestream, decoded a strip of rows at a time.
pub(super) struct Values<'a> {
    image: Image,
    data: Section<'a>,
    width: u32,
    height: u32,
    /// The rows of a strip, the next strip's first row, and the samples of this one.
    rows: u32,
    row: u32,
    strip: std::vec::IntoIter<i32>,
}

impl<'a> Values<'a> {
    /// The `count` values of `bits` bits in `data`. What the headers say is checked against both
    /// before anything is decoded: a codestream of another precision has other values.
    pub(super) fn of(data: &'a [u8], count: usize, bits: u32) -> Result<Values<'a>, Skip> {
        Values::in_strips(data, count, bits, STRIP)
    }

    /// [`Values::of`], with strips of about `strip` samples.
    pub(super) fn in_strips(data: &'a [u8], count: usize, bits: u32, strip: usize) -> Result<Values<'a>, Skip> {
        // A codestream and not a JP2 file, whose boxes may say the samples aren't the values.
        if !data.starts_with(&[0xff, 0x4f]) {
            return Err(Skip::Damaged("a data section that isn't a JPEG 2000 codestream".to_string()));
        }
        let data = Section(data);
        let image = Image::open(&data).map_err(skip)?;
        let [component] = image.components() else {
            return Err(Skip::Other("GRIB2 JPEG 2000 packing (template 5.40) with several components".to_string()));
        };
        if component.signed || (component.dx, component.dy) != (1, 1) {
            let what = if component.signed { "signed values" } else { "subsampled values" };
            return Err(Skip::Other(format!("GRIB2 JPEG 2000 packing (template 5.40) with {what}")));
        }
        if u32::from(component.precision) != bits {
            return Err(Skip::Damaged("a JPEG 2000 codestream of another number of bits than its field says".to_string()));
        }
        let (width, height) = (component.width, component.height);
        if u64::from(width) * u64::from(height) != count as u64 {
            return Err(Skip::Damaged("a JPEG 2000 codestream of another number of values than its field says".to_string()));
        }
        let strips = count.div_ceil(strip.max(1)).max(1);
        let rows = (height as usize).div_ceil(strips).next_multiple_of(ROWS);
        let rows = u32::try_from(rows).unwrap_or(height);
        Ok(Values { image, data, width, height, rows, row: 0, strip: Vec::new().into_iter() })
    }

    /// The rows of a strip.
    #[cfg(test)]
    pub(super) fn rows(&self) -> u32 {
        self.rows
    }

    /// The next value. An error for one the codestream doesn't give whole: the decoder fills in
    /// what is missing or damaged and says so, which would read as any other value here.
    pub(super) fn next(&mut self) -> Result<u32, Skip> {
        loop {
            if let Some(v) = self.strip.next() {
                return Ok(v as u32);
            }
            if self.row >= self.height {
                return Err(Skip::Damaged("a JPEG 2000 codestream shorter than its values".to_string()));
            }
            self.strip = self.decode()?.into_iter();
        }
    }

    /// The samples of the next strip.
    fn decode(&mut self) -> Result<Vec<i32>, Skip> {
        // The strip before is done with: not held beside the next.
        self.strip = Vec::new().into_iter();
        crate::progress::check().map_err(|_| Skip::Cancelled)?;
        let height = self.rows.min(self.height - self.row);
        let samples = self.width as usize * height as usize;
        let request = Request { y: self.row, width: self.width, height, ..Request::default() };
        let control = Control { threads: crate::threads::for_items(samples / PER_THREAD), ..Control::default() };
        let mut decoded = self.image.decode(&self.data, &request, &control).map_err(skip)?;
        if let Some(note) = decoded.notes.first().or(self.image.notes().first()) {
            return Err(Skip::Damaged(format!("JPEG 2000 data: {note}")));
        }
        self.row += height;
        let plane = decoded.planes.pop().map(|p| p.data).unwrap_or_default();
        if plane.len() != samples {
            return Err(Skip::Damaged("a JPEG 2000 codestream shorter than its values".to_string()));
        }
        Ok(plane)
    }
}
