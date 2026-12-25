//! Fractal heaps: where links, attributes and shared messages go when there are many.

use std::collections::BTreeMap;

use super::btree2::Tree;
use super::bytes::{checked, uint_le, width_of};
use super::dataset::parse_filters;
use super::file::Shared;
use crate::filters::{self, Filter};
use crate::{Error, Result, Source, format_error};

/// The largest object the heap may hold here.
const MAX_OBJECT: u64 = 1 << 30;

pub(crate) struct FractalHeap<'a> {
    shared: &'a Shared,
    id_len: usize,
    max_managed: u64,
    huge: Option<u64>,
    width: u64,
    start: u64,
    max_direct: u64,
    /// The size of the heap's address space, as a power of two.
    bits: u32,
    root: Option<u64>,
    root_rows: u32,
    root_filtered: (u64, u32),
    filters: Vec<Filter>,
    checksummed: bool,
    /// The blocks read so far, unfiltered, by their offset in the heap.
    blocks: BTreeMap<u64, Vec<u8>>,
    huge_records: Option<Vec<Vec<u8>>>,
}

struct Direct {
    offset: u64,
    size: u64,
    address: u64,
    /// The size in the file and the filters passed over, when the heap has filters.
    filtered: Option<(u64, u32)>,
}

impl<'a> FractalHeap<'a> {
    pub fn open(shared: &'a Shared, src: &dyn Source, address: u64) -> Result<Self> {
        let (offset, length) = (u64::from(shared.widths.offset), u64::from(shared.widths.length));
        let fixed = 4 + 1 + 2 + 2 + 1 + 4 + 12 * length + 3 * offset + 2 + 2 + 2 + 2;
        let head = shared.metadata(src, address, fixed + 4)?;
        let filter_len = head.get(7..9).map_or(0, uint_le);
        let size = fixed + if filter_len > 0 { length + 4 + filter_len } else { 0 } + 4;
        let block = shared.metadata(src, address, size)?;
        let mut c = shared.cursor(checked(&block, "a heap")?);
        c.expect(b"FRHP")?;
        c.version("fractal heap", 0)?;
        let id_len = usize::from(c.u16()?);
        c.skip(2)?;
        let flags = c.u8()?;
        let max_managed = u64::from(c.u32()?);
        c.length()?;
        let huge = c.address()?;
        c.length()?;
        c.address()?;
        for _ in 0..8 {
            c.length()?;
        }
        let width = u64::from(c.u16()?);
        let start = c.length()?;
        let max_direct = c.length()?;
        let bits = u32::from(c.u16()?);
        c.skip(2)?;
        let root = c.address()?;
        let root_rows = u32::from(c.u16()?);
        let (mut root_filtered, mut filters) = ((0, 0), Vec::new());
        if filter_len > 0 {
            root_filtered = (c.length()?, c.u32()?);
            filters = parse_filters(&mut c)?;
        }
        let powers = [width, start, max_direct].iter().all(|n| n.is_power_of_two());
        if !powers || start > max_direct || max_direct > 1 << 32 || bits > 64 || root_rows > 64 {
            return format_error("a heap's block sizes can't be right");
        }
        Ok(Self {
            shared,
            id_len,
            max_managed,
            huge,
            width,
            start,
            max_direct,
            bits,
            root,
            root_rows,
            root_filtered,
            filters,
            checksummed: flags & 2 != 0,
            blocks: BTreeMap::new(),
            huge_records: None,
        })
    }

    fn offset_width(&self) -> usize {
        self.bits.div_ceil(8) as usize
    }

    /// The object with a heap ID.
    pub fn get(&mut self, src: &dyn Source, id: &[u8]) -> Result<Vec<u8>> {
        let id = id.get(..self.id_len).unwrap_or(id);
        let mut c = self.shared.cursor(id);
        let first = c.u8()?;
        if first >> 6 != 0 {
            return Err(Error::Unsupported("an unknown version of heap ID".into()));
        }
        match first >> 4 & 3 {
            0 => {
                let at = c.uint(self.offset_width())?;
                let len = c.uint(width_of(self.max_managed.min(self.max_direct)))?;
                self.managed(src, at, len)
            }
            1 => self.huge(src, c.rest()),
            2 => {
                let mut len = usize::from(first & 15);
                if self.id_len > 18 {
                    len = len << 8 | usize::from(c.u8()?);
                }
                Ok(c.bytes(len + 1)?.to_vec())
            }
            _ => format_error("a heap ID is of an unknown type"),
        }
    }

    fn managed(&mut self, src: &dyn Source, at: u64, len: u64) -> Result<Vec<u8>> {
        let near = self.blocks.range(..=at).next_back();
        let found = near.filter(|(offset, block)| at - **offset < block.len() as u64).map(|(offset, _)| *offset);
        let offset = match found {
            Some(offset) => offset,
            None => {
                let direct = self.locate(src, at)?;
                let block = self.direct_block(src, &direct)?;
                self.blocks.insert(direct.offset, block);
                direct.offset
            }
        };
        let block = self.blocks.get(&offset).map(Vec::as_slice).unwrap_or_default();
        usize::try_from(at - offset)
            .ok()
            .and_then(|start| block.get(start..start.checked_add(len as usize)?))
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error::Format(format!("a heap object at {at} runs past its block")))
    }

    /// The size of the blocks in a row of an indirect block.
    fn row_size(&self, row: u32) -> u64 {
        self.start.checked_shl(row.saturating_sub(1)).unwrap_or(0)
    }

    fn locate(&self, src: &dyn Source, at: u64) -> Result<Direct> {
        let missing = || Error::Format(format!("there is nothing at {at} in a heap"));
        let mut address = self.root.ok_or_else(missing)?;
        let filtered = !self.filters.is_empty();
        if self.root_rows == 0 {
            return Ok(Direct { offset: 0, size: self.start, address, filtered: filtered.then_some(self.root_filtered) });
        }
        let direct_rows = self.max_direct.ilog2() - self.start.ilog2() + 2;
        let (mut base, mut rows) = (0_u64, self.root_rows);
        loop {
            // The row and column of the block that holds `at`.
            let within = at.checked_sub(base).ok_or_else(missing)?;
            let first = self.width * self.start;
            let row = if within < first { 0 } else { (within / first).ilog2() + 1 };
            if row >= rows {
                return Err(missing());
            }
            let size = self.row_size(row);
            let row_start = if row == 0 { 0 } else { first << (row - 1) };
            let column = (within - row_start) / size;
            let offset = base + row_start + column * size;

            let width = u64::from(self.shared.widths.offset);
            let entry = width + if filtered { u64::from(self.shared.widths.length) + 4 } else { 0 };
            let direct_entries = u64::from(rows.min(direct_rows)) * self.width;
            let indirect_entries = u64::from(rows.saturating_sub(direct_rows)) * self.width;
            let head = 5 + width + self.offset_width() as u64;
            let len = head + direct_entries * entry + indirect_entries * width + 4;
            let block = self.shared.metadata(src, address, len)?;
            let mut c = self.shared.cursor(checked(&block, "a heap's index")?);
            c.expect(b"FHIB")?;
            c.version("heap index", 0)?;
            c.address()?;
            c.skip(self.offset_width())?;
            let index = u64::from(row) * self.width + column;
            if row < direct_rows {
                c.skip((index * entry) as usize)?;
                let address = c.address()?.ok_or_else(missing)?;
                let filtered = if filtered { Some((c.length()?, c.u32()?)) } else { None };
                return Ok(Direct { offset, size, address, filtered });
            }
            c.skip((direct_entries * entry + (index - direct_entries) * width) as usize)?;
            address = c.address()?.ok_or_else(missing)?;
            base = offset;
            // Fewer rows than here, so this ends.
            rows = (size / first).checked_ilog2().ok_or_else(missing)? + 1;
        }
    }

    fn direct_block(&self, src: &dyn Source, block: &Direct) -> Result<Vec<u8>> {
        let mut bytes = match block.filtered {
            None => self.shared.metadata(src, block.address, block.size)?.into_owned(),
            Some((size, mask)) => self.unfilter(src, block.address, size, mask, block.size)?,
        };
        if !bytes.starts_with(b"FHDB") {
            return format_error("a heap block doesn't start with its signature");
        }
        if self.checksummed {
            // The checksum is over the block with zeros in the checksum's place.
            let at = 5 + usize::from(self.shared.widths.offset) + self.offset_width();
            let sum = bytes.get_mut(at..at + 4).and_then(|field| {
                let sum = <[u8; 4]>::try_from(&*field).ok()?;
                field.fill(0);
                Some(u32::from_le_bytes(sum))
            });
            if sum != Some(super::bytes::lookup3(&bytes)) && !cfg!(fuzzing) {
                return format_error("the checksum of a heap block is wrong: the file is damaged");
            }
        }
        Ok(bytes)
    }

    fn unfilter(&self, src: &dyn Source, address: u64, size: u64, mask: u32, len: u64) -> Result<Vec<u8>> {
        if len > MAX_OBJECT {
            return Err(Error::TooLarge(format!("a heap object of {len} bytes")));
        }
        let bytes = self.shared.metadata(src, address, size)?;
        Ok(filters::decode(&self.filters, mask, bytes, len as usize, len as usize)?.into_owned())
    }

    /// An object stored on its own. Its ID holds where it is when that fits, or else its key in
    /// the heap's B-tree.
    fn huge(&mut self, src: &dyn Source, id: &[u8]) -> Result<Vec<u8>> {
        let widths = self.shared.widths;
        let filtered = !self.filters.is_empty();
        let place = usize::from(widths.offset) + usize::from(widths.length);
        let direct = place + if filtered { 4 + usize::from(widths.length) } else { 0 };
        let record;
        let place = if self.id_len > direct {
            id
        } else {
            let mut c = self.shared.cursor(id);
            let key = c.uint(usize::from(widths.length).min(self.id_len.saturating_sub(1)))?;
            if self.huge_records.is_none() {
                let Some(tree) = self.huge else {
                    return format_error("a heap has no index of its large objects");
                };
                self.huge_records = Some(Tree::open(self.shared, src, tree)?.records()?);
            }
            let found =
                self.huge_records.iter().flatten().find(|record| {
                    record.get(direct..).is_some_and(|end| self.shared.cursor(end).length().is_ok_and(|found| found == key))
                });
            match found {
                Some(found) => {
                    record = found.clone();
                    &record
                }
                None => return format_error(format!("large object {key} isn't in its heap")),
            }
        };
        let mut c = self.shared.cursor(place);
        let Some(address) = c.address()? else {
            return format_error("a large heap object has no address");
        };
        let size = c.length()?;
        if filtered {
            let mask = c.u32()?;
            let len = c.length()?;
            self.unfilter(src, address, size, mask, len)
        } else {
            Ok(self.shared.metadata(src, address, size)?.into_owned())
        }
    }
}
