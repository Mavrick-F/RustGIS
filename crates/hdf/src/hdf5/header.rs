//! Object headers: the messages that describe a group, a dataset or a named datatype.

use std::collections::{BTreeSet, VecDeque};

use super::bytes::{Cursor, checked};
use super::file::Shared;
use super::fractal::FractalHeap;
use crate::{Error, Result, Source, format_error};

pub(crate) const DATASPACE: u16 = 0x01;
pub(crate) const LINK_INFO: u16 = 0x02;
pub(crate) const DATATYPE: u16 = 0x03;
pub(crate) const FILL_OLD: u16 = 0x04;
pub(crate) const FILL: u16 = 0x05;
pub(crate) const LINK: u16 = 0x06;
pub(crate) const EXTERNAL_FILES: u16 = 0x07;
pub(crate) const LAYOUT: u16 = 0x08;
pub(crate) const FILTERS: u16 = 0x0b;
pub(crate) const ATTRIBUTE: u16 = 0x0c;
pub(crate) const COMMENT: u16 = 0x0d;
pub(crate) const SHARED_TABLE: u16 = 0x0f;
const CONTINUATION: u16 = 0x10;
pub(crate) const SYMBOL_TABLE: u16 = 0x11;
pub(crate) const MODIFIED: u16 = 0x12;
pub(crate) const DRIVER: u16 = 0x14;
pub(crate) const METADATA_IMAGE: u16 = 0x18;
pub(crate) const ATTRIBUTE_INFO: u16 = 0x15;
/// The last message type of the specification.
const LAST_KNOWN: u16 = 0x18;

const MAX_BLOCKS: usize = 4096;
const MAX_MESSAGES: usize = 1 << 20;
/// Guessed size of a header, so that one read holds most of them.
const GUESS: u64 = 512;

#[derive(Debug, Clone)]
pub(crate) struct Message {
    pub kind: u16,
    /// Whether `data` says where the message is instead of being it.
    pub shared: bool,
    pub order: Option<u16>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct Header {
    pub messages: Vec<Message>,
    /// The modification time a version 2 header holds.
    pub modified: Option<u32>,
}

#[derive(Default)]
struct Blocks {
    todo: VecDeque<(u64, u64)>,
    seen: BTreeSet<u64>,
    messages: Vec<Message>,
}

impl Header {
    pub fn read(shared: &Shared, src: &dyn Source, address: u64) -> Result<Self> {
        let head = shared.metadata_up_to(src, address, GUESS)?;
        if head.starts_with(b"OHDR") { Self::read_v2(shared, src, address, &head) } else { Self::read_v1(shared, src, address, &head) }
    }

    fn read_v1(shared: &Shared, src: &dyn Source, address: u64, head: &[u8]) -> Result<Self> {
        let mut c = shared.cursor(head);
        if c.u8()? != 1 {
            return format_error(format!("there is no object header at address {address}"));
        }
        c.skip(1)?;
        let count = usize::from(c.u16()?);
        c.skip(4)?;
        let size = u64::from(c.u32()?);
        let mut blocks = Blocks::default();
        blocks.todo.push_back((address.saturating_add(16), size));
        while let Some((at, size)) = blocks.next()? {
            let block = shared.metadata(src, at, size)?;
            let mut c = shared.cursor(&block);
            // A damaged count hides none of the messages: the block's size says where they end.
            while c.remaining() >= 8 {
                let kind = c.u16()?;
                let len = usize::from(c.u16()?);
                if blocks.messages.len() >= count && c.remaining() < len.saturating_add(4) {
                    break;
                }
                let flags = c.u8()?;
                c.skip(3)?;
                blocks.add(shared, kind, flags, None, c.bytes(len)?)?;
            }
        }
        Ok(Self { messages: blocks.messages, modified: None })
    }

    fn read_v2(shared: &Shared, src: &dyn Source, address: u64, head: &[u8]) -> Result<Self> {
        let mut c = shared.cursor(head);
        c.skip(4)?;
        c.version("object header", 2)?;
        let flags = c.u8()?;
        let mut modified = None;
        if flags & 0x20 != 0 {
            c.skip(4)?;
            modified = Some(c.u32()?);
            c.skip(8)?;
        }
        if flags & 0x10 != 0 {
            c.skip(4)?;
        }
        let size = c.uint(1 << (flags & 3))?;
        let mut start = c.position();
        let first = size.checked_add(start as u64 + 4).ok_or(Error::Truncated { at: address })?;
        let mut blocks = Blocks::default();
        blocks.todo.push_back((address, first));
        let tracked = flags & 4 != 0;
        let prefix = if tracked { 6 } else { 4 };
        while let Some((at, size)) = blocks.next()? {
            let block = shared.metadata(src, at, size)?;
            let mut c = shared.cursor(checked(&block, "an object header")?);
            if start == 0 {
                c.expect(b"OCHK")?;
            } else {
                c.skip(start)?;
                start = 0;
            }
            while c.remaining() >= prefix {
                let kind = c.u8()?.into();
                let len = usize::from(c.u16()?);
                let flags = c.u8()?;
                let order = if tracked { Some(c.u16()?) } else { None };
                blocks.add(shared, kind, flags, order, c.bytes(len)?)?;
            }
        }
        Ok(Self { messages: blocks.messages, modified })
    }

    /// The first message of a type, fetched from where it is shared.
    pub fn find(&self, shared: &Shared, src: &dyn Source, kind: u16) -> Result<Option<Resolved>> {
        self.messages.iter().find(|m| m.kind == kind).map(|m| m.resolve(shared, src)).transpose()
    }

    pub fn has(&self, kind: u16) -> bool {
        self.messages.iter().any(|m| m.kind == kind)
    }
}

impl Blocks {
    fn next(&mut self) -> Result<Option<(u64, u64)>> {
        let next = self.todo.pop_front();
        if let Some((at, _)) = next
            && (!self.seen.insert(at) || self.seen.len() > MAX_BLOCKS)
        {
            return format_error("an object header's blocks never end");
        }
        Ok(next)
    }

    fn add(&mut self, shared: &Shared, kind: u16, flags: u8, order: Option<u16>, data: &[u8]) -> Result<()> {
        if self.messages.len() >= MAX_MESSAGES {
            return format_error("an object header has too many messages");
        }
        if kind == CONTINUATION {
            let mut c = shared.cursor(data);
            if let Some(at) = c.address()? {
                self.todo.push_back((at, c.length()?));
            }
        }
        if flags & 0x80 != 0 && kind > LAST_KNOWN {
            return Err(Error::Unsupported(format!("an object uses message type {kind}, which its writer says a reader must know")));
        }
        self.messages.push(Message { kind, shared: flags & 2 != 0, order, data: data.to_vec() });
        Ok(())
    }
}

/// A message's own bytes, and the address of the named datatype they came from.
pub(crate) struct Resolved {
    pub data: Vec<u8>,
    pub committed: Option<u64>,
}

impl Message {
    pub fn resolve(&self, shared: &Shared, src: &dyn Source) -> Result<Resolved> {
        if self.shared {
            follow(shared, src, self.kind, &mut shared.cursor(&self.data), 0)
        } else {
            Ok(Resolved { data: self.data.clone(), committed: None })
        }
    }
}

/// Reads the message a "shared message" record points at.
pub(crate) fn follow(shared: &Shared, src: &dyn Source, kind: u16, c: &mut Cursor<'_>, depth: u8) -> Result<Resolved> {
    let version = c.u8()?;
    let place = c.u8()?;
    let address = match version {
        1 => {
            c.skip(6)?;
            // Releases before 1.6 put the object's symbol table entry here, which starts with
            // where its name is; the specification now has the address alone.
            if c.remaining() >= usize::from(c.widths().length) + usize::from(c.widths().offset) + 24 {
                c.length()?;
            }
            c.address()?
        }
        2 => c.address()?,
        3 if place == 1 => {
            let id = c.bytes(8)?;
            // An index's flags number the messages by their types.
            let index = shared.shared_messages.iter().find(|index| kind < 16 && index.types & 1 << kind != 0);
            let Some(heap) = index.and_then(|index| index.heap) else {
                return format_error("a shared message has no heap to be in");
            };
            let data = FractalHeap::open(shared, src, heap)?.get(src, id)?;
            return Ok(Resolved { data, committed: None });
        }
        3 => c.address()?,
        v => return Err(Error::Unsupported(format!("shared message version {v} isn't one this reader knows"))),
    };
    let Some(address) = address else {
        return format_error("a shared message has no address");
    };
    if depth > 8 {
        return format_error("shared messages point at each other");
    }
    let header = Header::read(shared, src, address)?;
    let Some(message) = header.messages.iter().find(|m| m.kind == kind) else {
        return format_error(format!("the object at address {address} doesn't hold the message shared from it"));
    };
    let data =
        if message.shared { follow(shared, src, kind, &mut shared.cursor(&message.data), depth + 1)?.data } else { message.data.clone() };
    Ok(Resolved { data, committed: (kind == DATATYPE).then_some(address) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdf5::bytes::Widths;

    /// The first releases put a whole symbol table entry in a shared message, whose first field
    /// is where the name is. No library around today writes it.
    #[test]
    fn a_shared_message_of_the_first_releases() {
        let shared = Shared {
            base: 0,
            widths: Widths { offset: 8, length: 8 },
            root: 0,
            shared_messages: Vec::new(),
            image: std::collections::BTreeMap::new(),
        };
        // An object header at 64 with one message: a datatype of eight bytes.
        let mut file = vec![0; 64];
        file.extend([1, 0, 1, 0, 1, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0]);
        file.extend([3, 0, 8, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        let head = [1, 0, 0, 0, 0, 0, 0, 0];
        let entry = [24_u64, 64, 0, 0, 0].map(u64::to_le_bytes).concat();
        for place in [[&head[..], &entry].concat(), [&head[..], &entry[8..16]].concat()] {
            let found = follow(&shared, &file, DATATYPE, &mut shared.cursor(&place), 0).unwrap();
            assert_eq!((found.data, found.committed), (vec![1, 2, 3, 4, 5, 6, 7, 8], Some(64)));
        }
    }
    /// A header that said it has fewer messages than its bytes hold lost the rest in silence.
    #[test]
    fn a_header_with_a_wrong_count_of_messages() {
        let shared = Shared {
            base: 0,
            widths: Widths { offset: 8, length: 8 },
            root: 0,
            shared_messages: Vec::new(),
            image: std::collections::BTreeMap::new(),
        };
        for count in [0, 1, 2, 3, 9] {
            let mut file = vec![0; 64];
            file.extend([1, 0, count, 0, 1, 0, 0, 0, 40, 0, 0, 0, 0, 0, 0, 0]);
            file.extend([3, 0, 8, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
            file.extend([12, 0, 8, 0, 0, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1]);
            // What is left over isn't a message.
            file.extend([0, 0, 200, 0, 0, 0, 0, 0]);
            let read = Header::read(&shared, &file, 64);
            if count > 2 {
                assert!(read.is_err());
            } else {
                assert_eq!(read.unwrap().messages.iter().map(|m| m.kind).collect::<Vec<_>>(), [3, 12]);
            }
        }
    }
}
