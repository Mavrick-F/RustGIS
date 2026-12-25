//! Local heaps, which hold an old-style group's names, and the global heap, which holds
//! variable-length values.

use std::collections::BTreeMap;
use std::ops::Range;

use super::file::Shared;
use crate::{Error, Result, Source, format_error};

/// A local heap's data.
pub(crate) struct LocalHeap(Vec<u8>);

impl LocalHeap {
    pub fn read(shared: &Shared, src: &dyn Source, address: u64) -> Result<Self> {
        let size = 8 + 2 * u64::from(shared.widths.length) + u64::from(shared.widths.offset);
        let block = shared.metadata(src, address, size)?;
        let mut c = shared.cursor(&block);
        c.expect(b"HEAP")?;
        c.version("local heap", 0)?;
        c.skip(3)?;
        let len = c.length()?;
        c.length()?;
        let Some(data) = c.address()? else { return Ok(Self(Vec::new())) };
        Ok(Self(shared.metadata(src, data, len)?.into_owned()))
    }

    /// The NUL-terminated text at an offset.
    pub fn text(&self, at: u64) -> Result<&[u8]> {
        let rest = usize::try_from(at).ok().and_then(|at| self.0.get(at..));
        rest.and_then(|rest| rest.split(|&b| b == 0).next()).ok_or_else(|| Error::Format(format!("a name is at {at}, outside its heap")))
    }
}

/// The global heap collections a read has used.
#[derive(Debug, Clone, Default)]
pub(crate) struct GlobalHeap(BTreeMap<u64, Collection>);

#[derive(Debug, Clone)]
struct Collection {
    bytes: Vec<u8>,
    objects: BTreeMap<u32, Range<usize>>,
}

impl GlobalHeap {
    /// Reads the collections at `addresses` that aren't here yet.
    pub fn load(&mut self, shared: &Shared, src: &dyn Source, addresses: &[u64]) -> Result<()> {
        let mut new: Vec<u64> = addresses.iter().copied().filter(|at| !self.0.contains_key(at)).collect();
        new.sort_unstable();
        new.dedup();
        // The smallest collection there is takes 4096 bytes.
        shared.prepare(src, new.iter().map(|&at| (at, 16)))?;
        for at in new {
            let collection = Collection::read(shared, src, at)?;
            self.0.insert(at, collection);
        }
        Ok(())
    }

    /// The object `index` of the collection at `address`, once loaded.
    pub fn get(&self, address: u64, index: u32) -> Result<&[u8]> {
        self.0
            .get(&address)
            .and_then(|c| c.bytes.get(c.objects.get(&index)?.clone()))
            .ok_or_else(|| Error::Format(format!("object {index} isn't in the global heap at {address}")))
    }
}

impl Collection {
    fn read(shared: &Shared, src: &dyn Source, address: u64) -> Result<Self> {
        let width = usize::from(shared.widths.length);
        let head = shared.metadata(src, address, 8 + width as u64)?;
        let mut c = shared.cursor(&head);
        c.expect(b"GCOL")?;
        c.version("global heap", 1)?;
        c.skip(3)?;
        let size = c.length()?;
        let bytes = shared.metadata(src, address, size)?.into_owned();
        let mut c = shared.cursor(&bytes);
        c.skip((8 + width).min(bytes.len()))?;
        c.align(8);
        let mut objects = BTreeMap::new();
        while c.remaining() >= 8 + width {
            let index = c.u16()?;
            c.skip(6)?;
            let len = c.length()?;
            c.align(8);
            if index == 0 {
                break;
            }
            let start = c.position();
            let end = usize::try_from(len).ok().and_then(|len| start.checked_add(len));
            let Some(end) = end.filter(|&end| end <= bytes.len()) else {
                return format_error(format!("an object of the global heap at {address} runs past its end"));
            };
            objects.insert(index.into(), start..end);
            c.skip(end - start)?;
            c.align(8);
        }
        Ok(Self { bytes, objects })
    }
}
