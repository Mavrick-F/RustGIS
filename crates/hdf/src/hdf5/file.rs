//! The superblock: where the root group is and how wide the file's addresses are.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use super::bytes::{Cursor, Widths, checked};
use super::header::{self, Header};
use super::object::{Object, Target};
use crate::{Error, Result, Source, format_error};

const SIGNATURE: &[u8; 8] = b"\x89HDF\r\n\x1a\n";
/// Metadata is asked for in whole blocks of this size, so walking a remote file's headers takes
/// few requests.
const BLOCK: u64 = 64 * 1024;
/// The most bytes one piece of metadata may take.
const MAX_METADATA: u64 = 1 << 30;

/// What every part of a file needs to read the others.
#[derive(Debug, Clone)]
pub(crate) struct Shared {
    /// Where the file's address zero is, past any user block.
    pub base: u64,
    pub widths: Widths,
    /// The address of the root group.
    pub root: u64,
    /// The fractal heaps of shared messages, with the message types each holds.
    pub shared_messages: Vec<SharedIndex>,
    /// Metadata the writer left together at the end, by address. It replaces what is there.
    pub image: BTreeMap<u64, Vec<u8>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SharedIndex {
    pub types: u16,
    pub heap: Option<u64>,
}

impl Shared {
    pub fn cursor<'a>(&self, bytes: &'a [u8]) -> Cursor<'a> {
        Cursor::new(bytes, self.widths)
    }

    /// A file address as a position in the source.
    pub fn position(&self, address: u64) -> Result<u64> {
        address.checked_add(self.base).ok_or_else(|| Error::Format(format!("address {address} is past any file's end")))
    }

    pub fn range(&self, address: u64, len: u64) -> Result<Range<u64>> {
        let start = self.position(address)?;
        let end = start.checked_add(len).ok_or(Error::Truncated { at: start })?;
        Ok(start..end)
    }

    /// Metadata at a file address.
    pub fn metadata<'s>(&self, src: &'s dyn Source, address: u64, len: u64) -> Result<Cow<'s, [u8]>> {
        if let Some(block) = self.imaged(address)
            && let Some(bytes) = usize::try_from(len).ok().and_then(|len| block.get(..len))
        {
            return Ok(Cow::Owned(bytes.to_vec()));
        }
        read_metadata(src, self.position(address)?, len)
    }

    /// What the metadata image has from an address on.
    fn imaged(&self, address: u64) -> Option<&[u8]> {
        let (start, block) = self.image.range(..=address).next_back()?;
        block.get(usize::try_from(address - start).ok()?..).filter(|rest| !rest.is_empty())
    }

    /// As much as there is of the `len` bytes of metadata at a file address.
    pub fn metadata_up_to<'s>(&self, src: &'s dyn Source, address: u64, len: u64) -> Result<Cow<'s, [u8]>> {
        if let Some(block) = self.imaged(address) {
            return Ok(Cow::Owned(block.get(..len.min(block.len() as u64) as usize).unwrap_or(block).to_vec()));
        }
        let at = self.position(address)?;
        let len = match src.len() {
            Some(end) => len.min(end.saturating_sub(at)),
            None => len,
        };
        read_metadata(src, at, len)
    }

    /// Asks the source for several pieces of metadata at once.
    pub fn prepare(&self, src: &dyn Source, blocks: impl IntoIterator<Item = (u64, u64)>) -> Result<()> {
        let mut ranges: Vec<Range<u64>> = Vec::new();
        for (address, len) in blocks {
            if self.imaged(address).is_some() {
                continue;
            }
            let range = widen(self.range(address, len)?, src.len());
            match ranges.last_mut() {
                Some(last) if range.start <= last.end && range.start >= last.start => {
                    last.end = last.end.max(range.end);
                }
                _ => ranges.push(range),
            }
        }
        if ranges.is_empty() { Ok(()) } else { src.prepare(&ranges) }
    }
}

fn widen(range: Range<u64>, end: Option<u64>) -> Range<u64> {
    let start = range.start - range.start % BLOCK;
    let stop = range.end.checked_next_multiple_of(BLOCK).unwrap_or(range.end);
    start..end.map_or(stop, |end| stop.min(end)).max(range.end)
}

fn read_metadata(src: &dyn Source, at: u64, len: u64) -> Result<Cow<'_, [u8]>> {
    if src.len().is_some_and(|end| at.checked_add(len).is_none_or(|stop| stop > end)) {
        return Err(Error::Truncated { at });
    }
    if len > MAX_METADATA {
        return Err(Error::TooLarge(format!("{len} bytes of metadata at byte {at}")));
    }
    src.read(at, len as usize).map_err(|error| match error {
        Error::Missing { .. } => {
            let range = widen(at..at.saturating_add(len), src.len());
            Error::Missing { at: range.start, len: range.end - range.start }
        }
        error => error,
    })
}

/// An open HDF5 file. It holds none of the file's bytes: every call takes the [`Source`] again.
#[derive(Debug, Clone)]
pub struct File {
    pub(crate) shared: Arc<Shared>,
    superblock: u8,
    notes: Vec<String>,
}

impl File {
    /// Whether a file starting with `bytes` is HDF5 with no user block before it.
    pub fn is_hdf5(bytes: &[u8]) -> bool {
        bytes.starts_with(SIGNATURE)
    }

    pub fn open(src: &dyn Source) -> Result<Self> {
        const DRIVER: &str = "the file names a driver: it may be one part of a family or multi file";
        let base = find_signature(src)?;
        let head = match src.len() {
            Some(end) => 256.min(end.saturating_sub(base)),
            None => 256,
        };
        let bytes = read_metadata(src, base, head)?;
        let mut c = Cursor::new(&bytes, Widths { offset: 8, length: 8 });
        c.skip(8)?;
        let superblock = c.u8()?;
        let mut notes = Vec::new();
        let (widths, stored_base, end, root, extension);
        match superblock {
            0 | 1 => {
                if c.u8()? != 0 || c.u8()? != 0 {
                    return Err(Error::Unsupported("an unknown version of the superblock's parts".into()));
                }
                c.skip(2)?;
                widths = checked_widths(c.u8()?, c.u8()?)?;
                c.skip(1 + 4 + 4)?;
                if superblock == 1 {
                    c.skip(4)?;
                }
                let mut c = c.with_widths(widths);
                stored_base = c.address()?;
                c.address()?;
                end = c.address()?;
                if c.address()?.is_some() {
                    notes.push(DRIVER.to_owned());
                }
                // The root group's entry starts with where its name is. The specification gives that
                // the width of an address, but files give it the width of a length.
                c.length()?;
                root = c.address()?;
                extension = None;
            }
            2 | 3 => {
                widths = checked_widths(c.u8()?, c.u8()?)?;
                let size = 12 + 4 * usize::from(widths.offset) + 4;
                let block = bytes.get(..size).ok_or(Error::Truncated { at: base })?;
                let mut c = Cursor::new(checked(block, "the superblock")?, widths);
                c.skip(11)?;
                if superblock == 3 && c.u8()? & 5 != 0 {
                    notes.push("the file is marked as open for writing: it may be incomplete".to_owned());
                } else if superblock == 2 {
                    c.skip(1)?;
                }
                stored_base = c.address()?;
                extension = c.address()?;
                end = c.address()?;
                root = c.address()?;
            }
            v => return Err(Error::Unsupported(format!("superblock version {v} isn't one this reader knows"))),
        }
        let Some(root) = root else {
            return format_error("the file has no root group");
        };
        if let (Some(end), Some(len)) = (end, src.len())
            // The end counts from the start of the file, user block and all.
            && let whole = end.saturating_sub(stored_base.unwrap_or(0)).saturating_add(base)
            && whole > len
        {
            notes.push(format!("the file is {len} bytes long but says it needs {whole}: some of it is missing"));
        }
        let mut shared = Shared { base, widths, root, shared_messages: Vec::new(), image: BTreeMap::new() };
        if let Some(at) = extension {
            let header = Header::read(&shared, src, at)?;
            // Before the rest, whose metadata may only be there.
            if let Some(message) = header.messages.iter().find(|m| m.kind == header::METADATA_IMAGE) {
                shared.image = metadata_image(&shared, src, &message.data)?;
            }
            for message in &header.messages {
                if message.kind == header::SHARED_TABLE {
                    shared.shared_messages = shared_table(&shared, src, &message.data)?;
                } else if message.kind == header::DRIVER {
                    notes.push(DRIVER.to_owned());
                }
            }
        }
        Ok(Self { shared: Arc::new(shared), superblock, notes })
    }

    /// The superblock's version, 0 to 3.
    pub fn superblock_version(&self) -> u8 {
        self.superblock
    }

    /// The bytes before the HDF5 part of the file.
    pub fn user_block(&self) -> u64 {
        self.shared.base
    }

    /// What was assumed or looks wrong about the file as a whole.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    pub fn root_address(&self) -> u64 {
        self.shared.root
    }

    pub fn root(&self, src: &dyn Source) -> Result<Object> {
        self.object_at(src, self.shared.root)
    }

    /// The object whose header is at a file address, such as a reference's.
    pub fn object_at(&self, src: &dyn Source, address: u64) -> Result<Object> {
        Object::read(&self.shared, src, address)
    }

    /// The object at a path such as `/group/data`, through soft links. A link to another file is
    /// an [`Error::Unsupported`] that names it.
    pub fn object(&self, src: &dyn Source, path: &str) -> Result<Object> {
        match find(&self.shared, src, path)? {
            Some(object) => Ok(object),
            None => format_error(format!("there is nothing at the path \"{path}\"")),
        }
    }
}

/// The object at a path, or none when a name on it doesn't exist.
pub(crate) fn find(shared: &Arc<Shared>, src: &dyn Source, path: &str) -> Result<Option<Object>> {
    let mut todo: Vec<String> = parts(path);
    let mut at = Object::read(shared, src, shared.root)?;
    let mut links = 0;
    while let Some(name) = todo.pop() {
        let Some(link) = at.link(src, &name)? else { return Ok(None) };
        match link.target {
            Target::Object(address) => at = Object::read(shared, src, address)?,
            Target::Soft(target) => {
                links += 1;
                if links > 64 {
                    return format_error(format!("the links on the path \"{path}\" never end"));
                }
                if target.starts_with('/') {
                    at = Object::read(shared, src, shared.root)?;
                }
                todo.extend(parts(&target));
            }
            Target::External { file, path } => {
                return Err(Error::Unsupported(format!("\"{name}\" is a link to \"{path}\" in another file, \"{file}\"")));
            }
            Target::Other { kind, .. } => {
                return Err(Error::Unsupported(format!("\"{name}\" is a link of the unknown type {kind}")));
            }
        }
    }
    Ok(Some(at))
}

/// A path's names, the first one last.
fn parts(path: &str) -> Vec<String> {
    path.split('/').rev().filter(|part| !part.is_empty() && *part != ".").map(str::to_owned).collect()
}

fn checked_widths(offset: u8, length: u8) -> Result<Widths> {
    if [offset, length].iter().all(|w| matches!(w, 2 | 4 | 8)) {
        Ok(Widths { offset, length })
    } else {
        Err(Error::Unsupported(format!("addresses of {offset} and lengths of {length} bytes")))
    }
}

/// The superblock is at byte 0, 512, 1024, 2048 and so on.
fn find_signature(src: &dyn Source) -> Result<u64> {
    let mut at = 0_u64;
    loop {
        let past = src.len().is_some_and(|end| at.saturating_add(8) > end);
        if past || at > 1 << 40 {
            return format_error("this isn't an HDF5 file: it has no HDF5 signature");
        }
        match read_metadata(src, at, 8) {
            Ok(bytes) if *bytes == *SIGNATURE => return Ok(at),
            Ok(_) => {}
            Err(Error::Truncated { .. }) => {
                return format_error("this isn't an HDF5 file: it has no HDF5 signature");
            }
            Err(error) => return Err(error),
        }
        at = if at == 0 { 512 } else { at * 2 };
    }
}

fn shared_table(shared: &Shared, src: &dyn Source, message: &[u8]) -> Result<Vec<SharedIndex>> {
    let mut c = shared.cursor(message);
    c.version("shared message table message", 0)?;
    let address = c.address()?;
    let count = c.u8()?;
    let Some(address) = address else { return Ok(Vec::new()) };
    let entry = 1 + 1 + 2 + 4 + 2 + 2 + 2 + 2 * u64::from(shared.widths.offset);
    let block = shared.metadata(src, address, 4 + u64::from(count) * entry + 4)?;
    let mut c = shared.cursor(checked(&block, "the shared message table")?);
    c.expect(b"SMTB")?;
    (0..count)
        .map(|_| {
            c.version("shared message index", 0)?;
            c.skip(1)?;
            let types = c.u16()?;
            c.skip(4 + 2 + 2 + 2)?;
            c.address()?;
            Ok(SharedIndex { types, heap: c.address()? })
        })
        .collect()
}

/// Reads the image of the metadata cache a writer may leave when it closes a file. The
/// specification's text lacks it: this layout is that of files libhdf5 1.10.10 wrote.
fn metadata_image(shared: &Shared, src: &dyn Source, message: &[u8]) -> Result<BTreeMap<u64, Vec<u8>>> {
    let mut c = shared.cursor(message);
    c.version("metadata image", 0)?;
    let (Some(address), size) = (c.address()?, c.length()?) else {
        return Ok(BTreeMap::new());
    };
    let block = shared.metadata(src, address, size)?;
    let mut c = shared.cursor(checked(&block, "the metadata image")?);
    c.expect(b"MDCI")?;
    c.version("metadata image", 0)?;
    // Flags, and the image's size again.
    c.skip(1)?;
    c.length()?;
    let count = c.u32()?;
    let mut image = BTreeMap::new();
    for _ in 0..count {
        // Its type, flags, ring and age; then how many blocks are to be written before it, and
        // how many of them changed.
        c.skip(4 + 2 + 2)?;
        let parents = c.u16()?;
        // Its place among those last used.
        c.skip(4)?;
        let address = c.address()?;
        let size = usize::try_from(c.length()?).map_err(|_| Error::Truncated { at: 0 })?;
        c.skip(usize::from(parents) * usize::from(shared.widths.offset))?;
        let bytes = c.bytes(size)?;
        if let Some(address) = address {
            image.insert(address, bytes.to_vec());
        }
    }
    Ok(image)
}
