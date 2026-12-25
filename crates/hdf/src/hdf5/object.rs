//! Groups, datasets and named datatypes, with their links and attributes.

use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use super::btree1::Walk;
use super::btree2::Tree;
use super::bytes::{Cursor, is_latin1, latin1_bytes, lookup3, text, uint_le};
use super::dataset::Dataset;
use super::datatype::{Charset, Datatype};
use super::file::Shared;
use super::fractal::FractalHeap;
use super::header::{self, Header};
use super::heap::LocalHeap;
use super::space::Dataspace;
use super::values::Values;
use super::virtual_data::{Files, Place};
use crate::{Error, Result, Source, format_error};

/// What an object is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Group,
    Dataset,
    /// A named (committed) datatype.
    Datatype,
    /// None of the three.
    Unknown,
}

/// An object's header: everything about it but its values.
#[derive(Debug, Clone)]
pub struct Object {
    shared: Arc<Shared>,
    address: u64,
    header: Header,
}

/// A name in a group.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub name: String,
    pub charset: Charset,
    /// The link's number in the order the group's links were made, when the group keeps it.
    pub order: Option<u64>,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// The object with its header at this address.
    Object(u64),
    /// A path, from this group unless it starts with `/`.
    Soft(String),
    /// A path in another file.
    External { file: String, path: String },
    /// A link type an application made up.
    Other { kind: u8, data: Vec<u8> },
}

/// A named value on an object.
#[derive(Debug, Clone)]
pub struct Attribute {
    shared: Arc<Shared>,
    pub name: String,
    pub charset: Charset,
    /// The attribute's number in the order they were made, when the object keeps it.
    pub order: Option<u32>,
    pub datatype: Arc<Datatype>,
    pub space: Dataspace,
    bytes: Vec<u8>,
}

impl Object {
    pub(crate) fn read(shared: &Arc<Shared>, src: &dyn Source, address: u64) -> Result<Self> {
        Ok(Self { shared: shared.clone(), address, header: Header::read(shared, src, address)? })
    }

    /// Where the object's header is. Two links to one object lead to the same address.
    pub fn address(&self) -> u64 {
        self.address
    }

    pub fn kind(&self) -> Kind {
        let has = |kind| self.header.has(kind);
        if has(header::LAYOUT) && has(header::DATASPACE) {
            Kind::Dataset
        } else if has(header::SYMBOL_TABLE) || has(header::LINK_INFO) || has(header::LINK) {
            Kind::Group
        } else if has(header::DATATYPE) {
            Kind::Datatype
        } else {
            Kind::Unknown
        }
    }

    pub fn dataset(&self, src: &dyn Source) -> Result<Dataset> {
        self.dataset_in(Place::new(src, None, &AtomicU32::new(0)))
    }

    /// The dataset, with the size of one made of growing datasets in other files taken from them.
    pub fn dataset_with(&self, src: &dyn Source, files: &dyn Files) -> Result<Dataset> {
        self.dataset_in(Place::new(src, Some(files), &AtomicU32::new(0)))
    }

    pub(crate) fn dataset_in(&self, place: Place<'_>) -> Result<Dataset> {
        if self.kind() != Kind::Dataset {
            return format_error(format!("the object at address {} isn't a dataset", self.address));
        }
        Dataset::read_header(&self.shared, place, &self.header)
    }

    /// The type a named datatype names, or a dataset's elements have.
    pub fn datatype(&self, src: &dyn Source) -> Result<Datatype> {
        let Some(message) = self.header.find(&self.shared, src, header::DATATYPE)? else {
            return format_error(format!("the object at address {} has no datatype", self.address));
        };
        let mut datatype = Datatype::parse(&mut self.shared.cursor(&message.data))?;
        datatype.committed = message.committed;
        Ok(datatype)
    }

    pub fn comment(&self, src: &dyn Source) -> Result<Option<String>> {
        let message = self.header.find(&self.shared, src, header::COMMENT)?;
        message.map(|m| Ok(text(self.shared.cursor(&m.data).text()?))).transpose()
    }

    /// When the object was last changed, in seconds from 1970, if it says.
    pub fn modified(&self, src: &dyn Source) -> Result<Option<u32>> {
        if self.header.modified.is_some() {
            return Ok(self.header.modified);
        }
        let Some(message) = self.header.find(&self.shared, src, header::MODIFIED)? else { return Ok(None) };
        let mut c = self.shared.cursor(&message.data);
        c.skip(4)?;
        c.u32().map(Some)
    }

    /// The links of a group, by name. None for what isn't a group.
    pub fn links(&self, src: &dyn Source) -> Result<Vec<Link>> {
        self.find_links(src, None)
    }

    pub fn link(&self, src: &dyn Source, name: &str) -> Result<Option<Link>> {
        let find = |bytes: &[u8]| Ok(self.find_links(src, Some(bytes))?.into_iter().find(|link| link.name == name));
        match (find(name.as_bytes())?, latin1_bytes(name)) {
            (None, Some(bytes)) => find(&bytes),
            (found, _) => Ok(found),
        }
    }

    /// All links, or those that may have a name.
    fn find_links(&self, src: &dyn Source, name: Option<&[u8]>) -> Result<Vec<Link>> {
        let mut links = Vec::new();
        for message in &self.header.messages {
            let mut c = self.shared.cursor(&message.data);
            match message.kind {
                header::LINK => links.push(parse_link(&mut self.shared.cursor(&message.resolve(&self.shared, src)?.data))?),
                header::SYMBOL_TABLE => {
                    if let (Some(tree), Some(heap)) = (c.address()?, c.address()?) {
                        self.symbols(src, tree, heap, name, &mut links)?;
                    }
                }
                header::LINK_INFO => {
                    c.version("link info", 0)?;
                    if c.u8()? & 1 != 0 {
                        c.u64()?;
                    }
                    if let (Some(heap), Some(tree)) = (c.address()?, c.address()?) {
                        self.dense_links(src, heap, tree, name, &mut links)?;
                    }
                }
                _ => {}
            }
        }
        links.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(links)
    }

    fn dense_links(&self, src: &dyn Source, heap: u64, tree: u64, name: Option<&[u8]>, links: &mut Vec<Link>) -> Result<()> {
        let mut heap = FractalHeap::open(&self.shared, src, heap)?;
        let tree = Tree::open(&self.shared, src, tree)?;
        if tree.kind != 5 {
            return format_error("a group's index of names isn't one");
        }
        // The records are in the order of the names' hashes.
        let wanted = name.map(|name| u64::from(lookup3(name)));
        let hash = |record: &[u8]| uint_le(record.get(..4).unwrap_or_default());
        tree.walk(
            &mut |before, after| {
                Ok(wanted.is_none_or(|wanted| before.is_none_or(|r| hash(r) <= wanted) && after.is_none_or(|r| hash(r) >= wanted)))
            },
            &mut |record| {
                if wanted.is_none_or(|wanted| wanted == hash(record)) {
                    let message = heap.get(src, record.get(4..).unwrap_or_default())?;
                    links.push(parse_link(&mut self.shared.cursor(&message))?);
                }
                Ok(())
            },
        )
    }

    fn symbols(&self, src: &dyn Source, tree: u64, heap: u64, name: Option<&[u8]>, links: &mut Vec<Link>) -> Result<()> {
        let heap = LocalHeap::read(&self.shared, src, heap)?;
        let widths = self.shared.widths;
        let mut nodes = Vec::new();
        Walk { shared: &self.shared, src, kind: 0, key: widths.length.into() }.run(
            tree,
            &mut |left, right| {
                // The names of a child are after the left key and up to the right one.
                let Some(name) = name else { return Ok(true) };
                Ok(heap.text(uint_le(left))? < name && name <= heap.text(uint_le(right))?)
            },
            &mut |_, address| {
                nodes.push(address);
                Ok(())
            },
        )?;
        self.shared.prepare(src, nodes.iter().map(|&at| (at, 8)))?;
        let entry = u64::from(widths.length) + u64::from(widths.offset) + 24;
        for address in nodes {
            let head = self.shared.metadata(src, address, 8)?;
            let mut c = self.shared.cursor(&head);
            c.expect(b"SNOD")?;
            c.version("symbol table", 1)?;
            c.skip(1)?;
            let count = u64::from(c.u16()?);
            let node = self.shared.metadata(src, address, 8 + count * entry)?;
            let mut c = self.shared.cursor(&node);
            c.skip(8)?;
            for _ in 0..count {
                let bytes = heap.text(c.length()?)?;
                let name = text(bytes);
                let object = c.address()?;
                let cache = c.u32()?;
                c.skip(4)?;
                let scratch = c.bytes(16)?;
                let target = match (cache, object) {
                    (2, _) => Target::Soft(text(heap.text(uint_le(scratch.get(..4).unwrap_or_default()))?)),
                    (_, Some(address)) => Target::Object(address),
                    (_, None) => return format_error(format!("the link \"{name}\" leads nowhere")),
                };
                let charset = if is_latin1(bytes) { Charset::Latin1 } else { Charset::Ascii };
                links.push(Link { name, charset, order: None, target });
            }
        }
        Ok(())
    }

    /// The object's attributes, in the order they were made where the object keeps it, or as the
    /// file holds them.
    pub fn attributes(&self, src: &dyn Source) -> Result<Vec<Attribute>> {
        let mut attributes = Vec::new();
        for message in &self.header.messages {
            if message.kind == header::ATTRIBUTE {
                let order = message.order.map(u32::from);
                let data = message.resolve(&self.shared, src)?.data;
                attributes.push(self.parse_attribute(src, &data, order)?);
            } else if message.kind == header::ATTRIBUTE_INFO {
                let mut c = self.shared.cursor(&message.data);
                c.version("attribute info", 0)?;
                let flags = c.u8()?;
                if flags & 1 != 0 {
                    c.u16()?;
                }
                if let (Some(heap), Some(tree)) = (c.address()?, c.address()?) {
                    self.dense_attributes(src, heap, tree, flags & 1 != 0, &mut attributes)?;
                }
            }
        }
        attributes.sort_by_key(|a| a.order);
        Ok(attributes)
    }

    fn dense_attributes(&self, src: &dyn Source, heap: u64, tree: u64, tracked: bool, attributes: &mut Vec<Attribute>) -> Result<()> {
        let mut heap = FractalHeap::open(&self.shared, src, heap)?;
        let tree = Tree::open(&self.shared, src, tree)?;
        if tree.kind != 8 {
            return format_error("an object's index of attributes isn't one");
        }
        let mut found = Vec::new();
        for record in tree.records()? {
            let mut c = self.shared.cursor(&record);
            let id = c.bytes(8)?;
            let flags = c.u8()?;
            let order = c.u32()?;
            let data = if flags & 2 != 0 {
                // The ID is in the file's heap of shared messages.
                let mut place = vec![3, 1];
                place.extend_from_slice(id);
                header::follow(&self.shared, src, header::ATTRIBUTE, &mut self.shared.cursor(&place), 0)?.data
            } else {
                heap.get(src, id)?
            };
            found.push((order, self.parse_attribute(src, &data, tracked.then_some(order))?));
        }
        // The tree goes by the names' hashes. An order may be stored though the object says it
        // keeps none: 0 for the attributes from before the tree was made, and more for later ones.
        // libhdf5 lists them by it.
        found.sort_by_key(|(order, _)| *order);
        attributes.extend(found.into_iter().map(|(_, attribute)| attribute));
        Ok(())
    }

    pub fn attribute(&self, src: &dyn Source, name: &str) -> Result<Option<Attribute>> {
        Ok(self.attributes(src)?.into_iter().find(|attribute| attribute.name == name))
    }

    fn parse_attribute(&self, src: &dyn Source, message: &[u8], order: Option<u32>) -> Result<Attribute> {
        let shared = &self.shared;
        let mut c = shared.cursor(message);
        let version = c.u8()?;
        let flags = c.u8()?;
        if !(1..=3).contains(&version) {
            return Err(Error::Unsupported(format!("attribute version {version} isn't one this reader knows")));
        }
        let sizes = [c.u16()?, c.u16()?, c.u16()?].map(usize::from);
        let charset = if version == 3 && c.u8()? == 1 { Charset::Utf8 } else { Charset::Ascii };
        let mut part = |size: usize| {
            let bytes = c.bytes(size)?;
            if version == 1 {
                c.skip((size.next_multiple_of(8) - size).min(c.remaining()))?;
            }
            Ok(bytes)
        };
        let [name, datatype, space] = [part(sizes[0])?, part(sizes[1])?, part(sizes[2])?];
        let name = name.split(|&b| b == 0).next().unwrap_or_default();
        let charset = if is_latin1(name) { Charset::Latin1 } else { charset };
        let name = text(name);
        let resolve = |bytes: &[u8], kind, is_shared: bool| -> Result<header::Resolved> {
            if is_shared && version > 1 {
                header::follow(shared, src, kind, &mut shared.cursor(bytes), 0)
            } else {
                Ok(header::Resolved { data: bytes.to_vec(), committed: None })
            }
        };
        let datatype = resolve(datatype, header::DATATYPE, flags & 1 != 0)?;
        let mut parsed = Datatype::parse(&mut shared.cursor(&datatype.data))?;
        parsed.committed = datatype.committed;
        let space = Dataspace::parse(shared, &resolve(space, header::DATASPACE, flags & 2 != 0)?.data)?;
        let size = space.len().and_then(|n| usize::try_from(n).ok()?.checked_mul(parsed.size));
        let data = c.rest();
        // What is short is for `read` to say, so the object's other attributes can be read.
        let bytes = size.and_then(|size| data.get(..size)).unwrap_or(data);
        let bytes = bytes.to_vec();
        Ok(Attribute { shared: shared.clone(), name, charset, order, datatype: Arc::new(parsed), space, bytes })
    }
}

impl Attribute {
    pub fn read(&self, src: &dyn Source) -> Result<Values> {
        let size = self.space.len().and_then(|n| usize::try_from(n).ok()?.checked_mul(self.datatype.size));
        if size != Some(self.bytes.len()) {
            return format_error(format!("the attribute \"{}\" is shorter than its shape", self.name));
        }
        Values::load(&self.shared, src, self.datatype.clone(), self.space.shape().to_vec(), self.bytes.clone())
    }
}

fn parse_link(c: &mut Cursor<'_>) -> Result<Link> {
    c.version("link", 1)?;
    let flags = c.u8()?;
    let kind = if flags & 8 != 0 { c.u8()? } else { 0 };
    let order = if flags & 4 != 0 { Some(c.u64()?) } else { None };
    let charset = if flags & 16 != 0 && c.u8()? == 1 { Charset::Utf8 } else { Charset::Ascii };
    let len = c.uint(1 << (flags & 3))?;
    let len = usize::try_from(len).map_err(|_| Error::Format("a link's name is too long".into()))?;
    let bytes = c.bytes(len)?;
    let charset = if is_latin1(bytes) { Charset::Latin1 } else { charset };
    let name = text(bytes);
    let target = if kind == 0 {
        match c.address()? {
            Some(address) => Target::Object(address),
            None => return format_error(format!("the link \"{name}\" leads nowhere")),
        }
    } else {
        let len = usize::from(c.u16()?);
        let data = c.bytes(len)?;
        match kind {
            1 => Target::Soft(text(data)),
            64 => {
                let mut c = Cursor::new(data, c.widths());
                if c.u8()? != 0 {
                    return Err(Error::Unsupported(format!("the external link \"{name}\" is of an unknown version")));
                }
                Target::External { file: text(c.text()?), path: text(c.text()?) }
            }
            kind => Target::Other { kind, data: data.to_vec() },
        }
    };
    Ok(Link { name, charset, order, target })
}
