//! Where a dataset's chunks are: every kind of chunk index, walked only for the chunks asked for.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use super::btree1::Walk;
use super::btree2::Tree;
use super::bytes::{checked, uint_le};
use super::file::Shared;
use crate::{Error, Result, Source, format_error};

/// The most chunks one request may touch.
pub(super) const MAX_CHUNKS: u64 = 1 << 26;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Index {
    /// No storage yet: every chunk is the fill value.
    None,
    BTree1(u64),
    Single {
        address: u64,
        filtered: Option<(u64, u32)>,
    },
    Implicit(u64),
    FixedArray(u64),
    ExtensibleArray(u64),
    BTree2(u64),
}

/// How a dataset is cut into chunks.
pub(crate) struct Grid<'a> {
    /// A chunk's size along each dimension, in elements.
    pub chunk: &'a [u64],
    /// The most chunks along each dimension, none where the dataset may grow without end.
    pub most: Vec<Option<u64>>,
    /// Bytes in a chunk before filters.
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// The chunk's place in the grid of chunks.
    pub at: Vec<u64>,
    pub address: u64,
    pub size: u64,
    pub mask: u32,
}

/// The chunks asked for along one dimension: those holding any of `count` positions `step` apart.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Span {
    pub start: u64,
    pub count: u64,
    pub step: u64,
    pub chunk: u64,
}

impl Span {
    fn first(&self) -> u64 {
        self.start / self.chunk
    }

    fn last(&self) -> u64 {
        (self.start + (self.count - 1) * self.step) / self.chunk
    }

    fn hits(&self, chunk: u64) -> bool {
        chunk >= self.first() && chunk <= self.last() && self.next(chunk) == Some(chunk)
    }

    /// The first chunk asked for at or after `chunk`.
    fn next(&self, chunk: u64) -> Option<u64> {
        let from = chunk.saturating_mul(self.chunk).saturating_sub(self.start).div_ceil(self.step);
        (from < self.count).then(|| (self.start + from * self.step) / self.chunk)
    }

    fn total(&self) -> u64 {
        (self.last() - self.first() + 1).min(self.count)
    }
}

pub(crate) struct Request<'a> {
    pub shared: &'a Shared,
    pub src: &'a dyn Source,
    pub grid: Grid<'a>,
    /// One for each dimension, none of them empty.
    pub spans: Vec<Span>,
    pub filtered: bool,
}

impl Request<'_> {
    fn hits(&self, at: &[u64]) -> bool {
        self.spans.len() == at.len() && self.spans.iter().zip(at).all(|(span, &at)| span.hits(at))
    }

    /// Whether a chunk between two others (in order, both included) may be one asked for.
    fn may_hit(&self, low: &[u64], high: &[u64]) -> bool {
        for (span, (&low, &high)) in self.spans.iter().zip(low.iter().zip(high)) {
            if low != high {
                return low > high || low <= span.last() && high >= span.first();
            }
            if !span.hits(low) {
                return false;
            }
        }
        true
    }

    /// Every place asked for, the last dimension fastest.
    fn places(&self) -> Result<Vec<Vec<u64>>> {
        let total = self.spans.iter().try_fold(1_u64, |n, span| n.checked_mul(span.total()));
        if total.is_none_or(|n| n > MAX_CHUNKS) {
            return Err(Error::TooLarge("the selection touches too many chunks: read a smaller part".into()));
        }
        let mut places = vec![Vec::new()];
        for span in &self.spans {
            let mut along = Vec::new();
            let mut next = span.next(0);
            while let Some(at) = next {
                along.push(at);
                next = span.next(at + 1);
            }
            places = places
                .iter()
                .flat_map(|place: &Vec<u64>| {
                    along.iter().map(move |&at| {
                        let mut place = place.clone();
                        place.push(at);
                        place
                    })
                })
                .collect();
        }
        Ok(places)
    }

    pub fn find(&self, index: &Index) -> Result<Vec<Found>> {
        let mut found = match *index {
            Index::None => Vec::new(),
            Index::BTree1(at) => self.btree1(at)?,
            Index::Single { address, filtered } => {
                let (size, mask) = filtered.unwrap_or((self.grid.bytes, 0));
                let at = vec![0; self.spans.len()];
                if self.hits(&at) { vec![Found { at, address, size, mask }] } else { Vec::new() }
            }
            Index::Implicit(address) => self.implicit(address)?,
            Index::FixedArray(at) => self.fixed_array(at)?,
            Index::ExtensibleArray(at) => self.extensible_array(at)?,
            Index::BTree2(at) => self.btree2(at)?,
        };
        found.sort_by(|a, b| a.at.cmp(&b.at));
        if found.windows(2).any(|pair| matches!(pair, [a, b] if a.at == b.at)) {
            return format_error("a chunk is in its index twice");
        }
        Ok(found)
    }

    fn btree1(&self, address: u64) -> Result<Vec<Found>> {
        let rank = self.spans.len();
        // Size, filter mask, and an offset for each dimension and for the element's bytes.
        let place = |key: &[u8]| -> Vec<u64> {
            key.get(8..).unwrap_or_default().as_chunks::<8>().0.iter().take(rank).map(|b| uint_le(b)).collect()
        };
        let scaled = |key: &[u8]| -> Vec<u64> { place(key).iter().zip(self.grid.chunk).map(|(at, size)| at / size).collect() };
        let mut found = Vec::new();
        let walk = Walk { shared: self.shared, src: self.src, kind: 1, key: 8 + 8 * (rank + 1) };
        walk.run(
            address,
            &mut |left, right| {
                // The right key is the start of the next child, or past the end.
                Ok(self.may_hit(&scaled(left), &scaled(right)))
            },
            &mut |key, address| {
                let at = scaled(key);
                if place(key).iter().zip(self.grid.chunk).any(|(at, size)| at % size != 0) {
                    return format_error("a chunk doesn't start where chunks do");
                }
                if self.hits(&at) {
                    let size = uint_le(key.get(..4).unwrap_or_default());
                    let mask = uint_le(key.get(4..8).unwrap_or_default()) as u32;
                    found.push(Found { at, address, size, mask });
                }
                Ok(())
            },
        )?;
        Ok(found)
    }

    fn btree2(&self, address: u64) -> Result<Vec<Found>> {
        let tree = Tree::open(self.shared, self.src, address)?;
        let rank = self.spans.len();
        let kind = if self.filtered { 11 } else { 10 };
        if tree.kind != kind || tree.record < 8 * rank {
            return format_error("a dataset's chunk index isn't one of chunks");
        }
        let place = |record: &[u8]| -> Vec<u64> {
            let from = record.len().saturating_sub(8 * rank);
            record.get(from..).unwrap_or_default().as_chunks::<8>().0.iter().map(|b| uint_le(b)).collect()
        };
        let mut found = Vec::new();
        let (first, last): (Vec<u64>, Vec<u64>) = self.spans.iter().map(|s| (s.first(), s.last())).unzip();
        tree.walk(
            &mut |before, after| {
                Ok(match (before.map(place), after.map(place)) {
                    (Some(low), Some(high)) => self.may_hit(&low, &high),
                    (Some(low), None) => low.cmp(&last) != Ordering::Greater,
                    (None, Some(high)) => high.cmp(&first) != Ordering::Less,
                    (None, None) => true,
                })
            },
            &mut |record| {
                let at = place(record);
                if self.hits(&at) {
                    let element = record.get(..record.len() - 8 * rank).unwrap_or_default();
                    found.extend(self.element(element, at)?);
                }
                Ok(())
            },
        )?;
        Ok(found)
    }

    /// What an index holds for a chunk: its address and, with filters, its size and mask.
    fn element(&self, bytes: &[u8], at: Vec<u64>) -> Result<Option<Found>> {
        let mut c = self.shared.cursor(bytes);
        let Some(address) = c.address()? else { return Ok(None) };
        let (size, mask) = if self.filtered { (c.uint(c.remaining().saturating_sub(4).min(8))?, c.u32()?) } else { (self.grid.bytes, 0) };
        Ok(Some(Found { at, address, size, mask }))
    }

    /// The number of chunks along the dimensions, as an array index counts them.
    fn fixed_counts(&self) -> Result<Vec<u64>> {
        self.grid.most.iter().map(|n| n.ok_or_else(|| Error::Format("a chunk index of a fixed size on a growing dataset".into()))).collect()
    }

    fn implicit(&self, address: u64) -> Result<Vec<Found>> {
        let counts = self.fixed_counts()?;
        let (bytes, end) = (self.grid.bytes, self.src.len().unwrap_or(u64::MAX));
        self.places()?
            .into_iter()
            .map(|at| {
                let start = linear(&at, &counts).and_then(|n| n.checked_mul(bytes)?.checked_add(address));
                match start.filter(|&start| start.checked_add(bytes).is_some_and(|stop| stop <= end)) {
                    Some(address) => Ok(Found { at, address, size: bytes, mask: 0 }),
                    None => Err(Error::Truncated { at: end }),
                }
            })
            .collect()
    }

    fn fixed_array(&self, address: u64) -> Result<Vec<Found>> {
        let widths = self.shared.widths;
        let (offset, length) = (u64::from(widths.offset), u64::from(widths.length));
        let head = self.shared.metadata(self.src, address, 8 + length + offset + 4)?;
        let mut c = self.shared.cursor(checked(&head, "a chunk index")?);
        c.expect(b"FAHD")?;
        c.version("fixed array", 0)?;
        self.client(c.u8()?)?;
        let size = u64::from(c.u8()?);
        let page_bits = c.u8()?;
        let count = c.length()?;
        let Some(data) = c.address()? else { return Ok(Vec::new()) };
        self.element_size(size)?;
        if page_bits > 32 {
            return format_error("a chunk index's pages are too large");
        }
        let counts = self.fixed_counts()?;
        let page = 1_u64 << page_bits;
        let mut elements = Elements::new(self);
        let prefix = 6 + offset;
        let mut wanted = Vec::new();
        for at in self.places()? {
            match linear(&at, &counts).filter(|&n| n < count) {
                Some(n) => wanted.push((n, at)),
                None => return format_error("a chunk index is smaller than its dataset"),
            }
        }
        if count <= page {
            let block = Block { address: data, head: prefix, magic: Some(*b"FADB"), count, size };
            elements.add(wanted.into_iter().map(|(n, at)| (block, n, at)));
            return elements.read();
        }
        let pages = count.div_ceil(page);
        let head = prefix + pages.div_ceil(8) + 4;
        let block = self.shared.metadata(self.src, data, head)?;
        let body = checked(&block, "a chunk index")?;
        let mut c = self.shared.cursor(body);
        c.expect(b"FADB")?;
        let bitmap = body.get(prefix as usize..).unwrap_or_default();
        for (n, at) in wanted {
            let number = n / page;
            if bit(bitmap, number) {
                let start =
                    head.checked_add(number * (page * size + 4)).and_then(|n| n.checked_add(data)).ok_or(Error::Truncated { at: data })?;
                let count = page.min(count - number * page);
                elements.add([(Block { address: start, head: 0, magic: None, count, size }, n % page, at)]);
            }
        }
        elements.read()
    }

    fn extensible_array(&self, address: u64) -> Result<Vec<Found>> {
        let widths = self.shared.widths;
        let (offset, length) = (u64::from(widths.offset), u64::from(widths.length));
        let head = self.shared.metadata(self.src, address, 12 + 6 * length + offset + 4)?;
        let mut c = self.shared.cursor(checked(&head, "a chunk index")?);
        c.expect(b"EAHD")?;
        c.version("extensible array", 0)?;
        self.client(c.u8()?)?;
        let size = u64::from(c.u8()?);
        let bits = u32::from(c.u8()?);
        let in_index = u64::from(c.u8()?);
        let least = u64::from(c.u8()?);
        let least_pointers = u64::from(c.u8()?);
        let page_bits = u32::from(c.u8()?);
        c.skip(6 * widths.length as usize)?;
        let Some(index) = c.address()? else { return Ok(Vec::new()) };
        self.element_size(size)?;
        if !least.is_power_of_two() || !least_pointers.is_power_of_two() || bits > 64 || page_bits > 32 || least.ilog2() > bits {
            return format_error("a chunk index's sizes can't be right");
        }
        let block_offset = u64::from(bits.div_ceil(8));
        // Super block `s` has 2^(s/2) data blocks of `least` * 2^((s+1)/2) elements.
        let supers = 1 + u64::from(bits - least.ilog2());
        let supers_in_index = u64::from(2 * least_pointers.ilog2()).min(supers);
        let pointers = 2 * (least_pointers - 1);
        let index_head = 6 + offset;
        let index_size = index_head + in_index * size + pointers * offset + (supers - supers_in_index) * offset + 4;
        let block = self.shared.metadata(self.src, index, index_size)?;
        let body = checked(&block, "a chunk index")?;
        self.shared.cursor(body).expect(b"EAIB")?;
        let pointer = |body: &[u8], at: u64| -> Result<Option<u64>> {
            let mut c = self.shared.cursor(body);
            c.skip(at as usize)?;
            c.address()
        };

        // The one dimension that grows is the slowest in the array's order.
        let growing = self.grid.most.iter().position(Option::is_none).unwrap_or(0);
        let mut order: Vec<usize> = (0..self.spans.len()).filter(|&d| d != growing).collect();
        order.insert(0, growing);
        let counts: Vec<u64> = order.iter().map(|&d| self.grid.most.get(d).copied().flatten().unwrap_or(u64::MAX)).collect();

        let page = 1_u64 << page_bits;
        let mut elements = Elements::new(self);
        let mut later: BTreeMap<u64, Vec<(u64, u64, u64, Vec<u64>)>> = BTreeMap::new();
        let mut found = Vec::new();
        for at in self.places()? {
            let turned: Vec<u64> = order.iter().filter_map(|&d| at.get(d).copied()).collect();
            let Some(n) = linear(&turned, &counts) else {
                return format_error("a chunk index is smaller than its dataset");
            };
            if n < in_index {
                let start = (index_head + n * size) as usize;
                let bytes = body.get(start..start + size as usize).unwrap_or_default();
                found.extend(self.element(bytes, at)?);
                continue;
            }
            let n = n - in_index;
            let super_block = u64::from((n / least + 1).ilog2());
            if super_block >= supers {
                return format_error("a chunk index is smaller than its dataset");
            }
            let within = n - least * ((1 << super_block) - 1);
            let each = least << super_block.div_ceil(2);
            let (data, element) = (within / each, within % each);
            if super_block < supers_in_index {
                // The data blocks of the super blocks before this one: 1, 1, 2, 2, 4, 4...
                let before: u64 = (0..super_block).map(|s| 1 << (s / 2)).sum();
                let at_pointer = index_head + in_index * size + (before + data) * offset;
                if let Some(address) = pointer(body, at_pointer)? {
                    let head = 6 + offset + block_offset;
                    if each > page {
                        let start = address.saturating_add(head + 4 + element / page * (page * size + 4));
                        let block = Block { address: start, head: 0, magic: None, count: page, size };
                        elements.add([(block, element % page, at)]);
                    } else {
                        let block = Block { address, head, magic: Some(*b"EADB"), count: each, size };
                        elements.add([(block, element, at)]);
                    }
                }
            } else {
                later.entry(super_block).or_default().push((each, data, element, at));
            }
        }

        // The blocks of pointers for the rest.
        let mut blocks = Vec::new();
        for (super_block, wanted) in later {
            let at = index_head + in_index * size + (pointers + super_block - supers_in_index) * offset;
            if let Some(address) = pointer(body, at)? {
                let each = least << super_block.div_ceil(2);
                let bitmap = if each > page { (each / page).div_ceil(8) } else { 0 };
                let data_blocks = 1_u64 << (super_block / 2);
                let len = 6 + offset + block_offset + data_blocks * (bitmap + offset) + 4;
                blocks.push((address, len, bitmap, data_blocks, wanted));
            }
        }
        self.shared.prepare(self.src, blocks.iter().map(|b| (b.0, b.1)))?;
        for (address, len, bitmap, data_blocks, wanted) in blocks {
            let block = self.shared.metadata(self.src, address, len)?;
            let body = checked(&block, "a chunk index")?;
            self.shared.cursor(body).expect(b"EASB")?;
            let start = 6 + offset + block_offset;
            for (each, data, element, at) in wanted {
                let Some(address) = pointer(body, start + data_blocks * bitmap + data * offset)? else { continue };
                let head = 6 + offset + block_offset;
                if bitmap > 0 {
                    let number = element / page;
                    let pages = body.get((start + data * bitmap) as usize..).unwrap_or_default();
                    if bit(pages, number) {
                        let start = address.saturating_add(head + 4 + number * (page * size + 4));
                        let block = Block { address: start, head: 0, magic: None, count: page, size };
                        elements.add([(block, element % page, at)]);
                    }
                } else {
                    let block = Block { address, head, magic: Some(*b"EADB"), count: each, size };
                    elements.add([(block, element, at)]);
                }
            }
        }
        found.extend(elements.read()?);
        Ok(found)
    }

    fn client(&self, id: u8) -> Result<()> {
        if id == u8::from(self.filtered) { Ok(()) } else { format_error("a chunk index disagrees with its dataset about filters") }
    }

    fn element_size(&self, size: u64) -> Result<()> {
        let offset = u64::from(self.shared.widths.offset);
        let right = if self.filtered { (offset + 5..=offset + 12).contains(&size) } else { size == offset };
        if right { Ok(()) } else { format_error("a chunk index's elements have the wrong size") }
    }
}

fn bit(map: &[u8], n: u64) -> bool {
    let byte = usize::try_from(n / 8).ok().and_then(|at| map.get(at)).copied().unwrap_or(0);
    byte & 0x80 >> (n % 8) != 0
}

/// A place's number, counting the last dimension fastest.
fn linear(at: &[u64], counts: &[u64]) -> Option<u64> {
    at.iter().zip(counts).try_fold(0_u64, |n, (&at, &count)| {
        if at >= count {
            None
        } else if n == 0 {
            Some(at)
        } else {
            n.checked_mul(count)?.checked_add(at)
        }
    })
}

/// A run of an array index's elements with its own checksum.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Block {
    address: u64,
    /// Bytes before the elements.
    head: u64,
    magic: Option<[u8; 4]>,
    count: u64,
    size: u64,
}

impl Block {
    fn len(&self) -> u64 {
        self.head.saturating_add(self.count.saturating_mul(self.size)).saturating_add(4)
    }
}

/// The elements to read, by the block they are in.
struct Elements<'a> {
    request: &'a Request<'a>,
    blocks: BTreeMap<Block, Vec<(u64, Vec<u64>)>>,
}

impl<'a> Elements<'a> {
    fn new(request: &'a Request<'a>) -> Self {
        Self { request, blocks: BTreeMap::new() }
    }

    fn add(&mut self, elements: impl IntoIterator<Item = (Block, u64, Vec<u64>)>) {
        for (block, n, at) in elements {
            match self.blocks.entry(block) {
                Entry::Occupied(mut entry) => entry.get_mut().push((n, at)),
                Entry::Vacant(entry) => {
                    entry.insert(vec![(n, at)]);
                }
            }
        }
    }

    fn read(self) -> Result<Vec<Found>> {
        let Request { shared, src, .. } = *self.request;
        shared.prepare(src, self.blocks.keys().map(|block| (block.address, block.len())))?;
        let mut found = Vec::new();
        for (block, elements) in self.blocks {
            let bytes = shared.metadata(src, block.address, block.len())?;
            let body = checked(&bytes, "a chunk index")?;
            if let Some(magic) = &block.magic {
                shared.cursor(body).expect(magic)?;
            }
            for (n, at) in elements {
                let start = (block.head + n * block.size) as usize;
                let element = body.get(start..start + block.size as usize).unwrap_or_default();
                found.extend(self.request.element(element, at)?);
            }
        }
        Ok(found)
    }
}
