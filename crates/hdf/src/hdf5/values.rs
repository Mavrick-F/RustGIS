//! Values read from a file, in the file's own type until they are asked for in another.

use std::sync::Arc;

use super::bytes::{Cursor, is_latin1, text};
use super::convert::{self, MAX_NUMBER, Order};
use super::datatype::{Class, Datatype, Normalization, ReferenceKind, StringPad};
use super::file::Shared;
use super::heap::GlobalHeap;
use super::region::Region;
use crate::{Error, Result, Source, collect, zeroed};

/// Runs `$body` with `$n` as a size the compiler knows, which lets it swap many bytes at once.
macro_rules! sized {
    ($size:expr, $n:ident => $body:expr, $other:expr) => {
        match $size {
            2 => {
                const $n: usize = 2;
                $body
            }
            4 => {
                const $n: usize = 4;
                $body
            }
            8 => {
                const $n: usize = 8;
                $body
            }
            _ => $other,
        }
    };
}

/// Turns round the bytes of every element.
fn swap(size: usize, bytes: &mut [u8]) {
    sized!(size, N => bytes.as_chunks_mut::<N>().0.iter_mut().for_each(|b| b.reverse()),
        bytes.chunks_exact_mut(size.max(1)).for_each(<[u8]>::reverse));
}

/// Copies elements with their bytes turned round.
fn swap_into(size: usize, from: &[u8], to: &mut [u8]) {
    sized!(size, N => {
        for (to, from) in to.as_chunks_mut::<N>().0.iter_mut().zip(from.as_chunks::<N>().0) {
            *to = *from;
            to.reverse();
        }
    }, {
        to.copy_from_slice(from);
        swap(size, to);
    });
}

/// The elements a read returned.
#[derive(Debug, Clone)]
pub struct Values {
    shared: Arc<Shared>,
    datatype: Arc<Datatype>,
    shape: Vec<u64>,
    bytes: Vec<u8>,
    heap: GlobalHeap,
    notes: Vec<String>,
}

/// One element, taken apart.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Integer(i128),
    Float(f64),
    Text(String),
    /// Text of any length that nobody set, which isn't the same as empty text.
    Unset,
    /// Opaque bytes, or numbers this reader has no form for.
    Bytes(Vec<u8>),
    /// A value of an enumeration, and its name when it has one.
    Enum(i128, Option<String>),
    Compound(Vec<(String, Value)>),
    List(Vec<Value>),
    Complex(f64, f64),
    /// The object at an address; none for a reference to nothing.
    Object(Option<u64>),
    /// A part of the dataset at an address.
    Region {
        object: Option<u64>,
        region: Region,
    },
    /// An attribute of the object at an address.
    Attribute {
        object: u64,
        name: String,
    },
    /// A reference that leads into another file.
    Elsewhere {
        file: String,
        reference: Box<Value>,
    },
}

impl Values {
    /// Takes elements as the file stores them, and reads the variable-length parts they point at.
    pub(crate) fn load(shared: &Arc<Shared>, src: &dyn Source, datatype: Arc<Datatype>, shape: Vec<u64>, bytes: Vec<u8>) -> Result<Self> {
        let mut heap = GlobalHeap::default();
        load_heap(shared, src, &datatype, &[&bytes], &mut heap)?;
        let mut values = Self { shared: shared.clone(), datatype, shape, bytes, heap, notes: Vec::new() };
        if values.datatype.latin1_names {
            values.notes.push("names of the type's members aren't UTF-8: they are read as Latin-1".into());
        }
        if holds_text(&values.datatype) {
            let mut count = 0;
            values.count_latin1(&values.datatype, &values.bytes, &mut count);
            if count > 0 {
                values.notes.push(format!("{count} texts aren't UTF-8: they are read as Latin-1"));
            }
        }
        Ok(values)
    }

    /// Counts the texts in elements that aren't UTF-8.
    fn count_latin1(&self, datatype: &Datatype, elements: &[u8], count: &mut usize) {
        for element in elements.chunks_exact(datatype.size.max(1)) {
            match &datatype.class {
                Class::Text { pad, .. } => *count += usize::from(is_latin1(unpad(element, *pad))),
                Class::VarText { pad, .. } => {
                    *count += usize::from(self.variable(element, 1).is_ok_and(|bytes| is_latin1(unpad(bytes, *pad))));
                }
                Class::Sequence(base) if holds_text(base) => {
                    if let Ok(elements) = self.variable(element, base.size) {
                        self.count_latin1(base, elements, count);
                    }
                }
                Class::Array { base, .. } if holds_text(base) => self.count_latin1(base, element, count),
                Class::Compound(members) => {
                    for member in members.iter().filter(|m| holds_text(&m.datatype)) {
                        let part = element.get(member.offset..member.offset + member.datatype.size);
                        self.count_latin1(&member.datatype, part.unwrap_or_default(), count);
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn with_notes(mut self, mut notes: Vec<String>) -> Self {
        notes.append(&mut self.notes);
        self.notes = notes;
        self
    }

    /// What was assumed about the values, such as text that isn't UTF-8, or a missing source read as the fill value.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    pub fn datatype(&self) -> &Datatype {
        &self.datatype
    }

    /// The size along each dimension; empty for one element.
    pub fn shape(&self) -> &[u64] {
        &self.shape
    }

    pub fn len(&self) -> usize {
        self.bytes.len() / self.datatype.size.max(1)
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The elements as the file stores them, [`Datatype::size`] bytes each.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    fn elements(&self) -> std::slice::ChunksExact<'_, u8> {
        self.bytes.chunks_exact(self.datatype.size.max(1))
    }

    /// The elements of numbers as little-endian machines hold them. Integers in a part of their
    /// bytes take all of them, and floating-point numbers of 4 and 8 bytes become IEEE ones; those
    /// of other sizes keep their layout. Text and opaque elements are as they are; types
    /// made of others are an error.
    pub fn to_le_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = zeroed(self.bytes.len())?;
        // Swapped on the way: a second pass over the copy took as long again.
        if self.is_swapped() {
            swap_into(self.datatype.size, &self.bytes, &mut bytes);
        } else {
            bytes.copy_from_slice(&self.bytes);
            self.make_little(&mut bytes)?;
        }
        Ok(bytes)
    }

    /// [`to_le_bytes`](Self::to_le_bytes) in the memory these values have, so without a copy.
    pub fn into_le_bytes(mut self) -> Result<Vec<u8>> {
        let mut bytes = std::mem::take(&mut self.bytes);
        self.make_little(&mut bytes)?;
        Ok(bytes)
    }

    /// Whether the elements are numbers that differ from a little-endian machine's just in the
    /// order of their bytes.
    fn is_swapped(&self) -> bool {
        number(&self.datatype).is_some_and(|n| n.plain(self.datatype.size).is_some() && n.order() == Order::Big)
    }

    fn make_little(&self, bytes: &mut [u8]) -> Result<()> {
        let size = self.datatype.size;
        let Some(number) = number(&self.datatype) else {
            return match self.datatype.class {
                Class::Text { .. } | Class::Opaque { .. } => Ok(()),
                _ => Err(not_numbers(&self.datatype)),
            };
        };
        let is_float = matches!(number.0, Class::Float(_));
        let signed = matches!(number.0, Class::Fixed { signed: true, .. });
        let mut set = |value: &dyn Fn(&[u8]) -> u128| {
            for element in bytes.chunks_exact_mut(size) {
                let value = value(element);
                if let Some(rest) = element.get_mut(MAX_NUMBER..) {
                    rest.fill(if signed && value >> 127 == 1 { 0xff } else { 0 });
                }
                let value = value.to_le_bytes();
                element.iter_mut().zip(value).for_each(|(to, from)| *to = from);
            }
        };
        match (number.plain(size), number.order(), size) {
            (Some(_), Order::Little, _) => {}
            (Some(_), Order::Big, _) => swap(size, bytes),
            (None, _, 4) if is_float => set(&|element| (number.to_f64(element) as f32).to_bits().into()),
            (None, _, 8) if is_float => set(&|element| number.to_f64(element).to_bits().into()),
            _ if !is_float => {
                set(&|element| number.to_integer(element).unwrap_or_default() as u128);
            }
            (_, Order::Big, _) => swap(size, bytes),
            (_, Order::Little, _) => {}
            (_, Order::Vax, _) => return Err(Error::Unsupported(format!("a VAX number of {size} bytes"))),
        }
        Ok(())
    }

    /// The elements as 64-bit floating-point numbers: the nearest one where a number has more
    /// digits. Enumerations and bit fields count as integers.
    pub fn to_f64(&self) -> Result<Vec<f64>> {
        let number = number(&self.datatype).ok_or_else(|| not_numbers(&self.datatype))?;
        macro_rules! fast {
            ($type:ty, $read:ident) => {
                collect(self.bytes.as_chunks().0.iter().map(|b| <$type>::$read(*b) as f64))?
            };
        }
        Ok(match (number.plain(self.datatype.size), number.order(), self.datatype.size) {
            (Some(Plain::Signed), Order::Little, 2) => fast!(i16, from_le_bytes),
            (Some(Plain::Signed), Order::Little, 4) => fast!(i32, from_le_bytes),
            (Some(Plain::Unsigned), Order::Little, 2) => fast!(u16, from_le_bytes),
            (Some(Plain::Float), Order::Little, 4) => fast!(f32, from_le_bytes),
            (Some(Plain::Float), Order::Little, 8) => fast!(f64, from_le_bytes),
            (Some(Plain::Signed), Order::Big, 2) => fast!(i16, from_be_bytes),
            (Some(Plain::Float), Order::Big, 4) => fast!(f32, from_be_bytes),
            (Some(Plain::Float), Order::Big, 8) => fast!(f64, from_be_bytes),
            _ => collect(self.elements().map(|element| number.to_f64(element)))?,
        })
    }

    /// The elements as integers, exactly. An error for floating-point numbers.
    pub fn to_i128(&self) -> Result<Vec<i128>> {
        let number = number(&self.datatype).ok_or_else(|| not_numbers(&self.datatype))?;
        if matches!(number.0, Class::Float(_)) {
            return Err(Error::Unsupported("the values are floating-point numbers, not integers".into()));
        }
        collect(self.elements().map(|element| number.to_integer(element).unwrap_or_default()))
    }

    /// The elements as text. An error for a type that isn't text.
    pub fn strings(&self) -> Result<Vec<String>> {
        if !matches!(self.datatype.class, Class::Text { .. } | Class::VarText { .. }) {
            return Err(Error::Unsupported("the values aren't text".into()));
        }
        self.elements()
            .map(|element| match self.value_of(&self.datatype, element)? {
                Value::Text(text) => Ok(text),
                _ => Ok(String::new()),
            })
            .collect()
    }

    /// One element, whatever its type.
    pub fn value(&self, index: usize) -> Result<Value> {
        let element = self.elements().nth(index);
        let element = element.ok_or_else(|| Error::Format(format!("there is no element {index}")))?;
        self.value_of(&self.datatype, element)
    }

    pub fn values(&self) -> impl Iterator<Item = Result<Value>> + '_ {
        self.elements().map(|element| self.value_of(&self.datatype, element))
    }

    fn value_of(&self, datatype: &Datatype, bytes: &[u8]) -> Result<Value> {
        let list = |base: &Datatype, bytes: &[u8]| {
            bytes.chunks_exact(base.size.max(1)).map(|b| self.value_of(base, b)).collect::<Result<Vec<Value>>>()
        };
        Ok(match &datatype.class {
            Class::Fixed { .. } | Class::Float(_) | Class::Bitfield { .. } | Class::Time { .. } => match number(datatype) {
                Some(number) => match number.to_integer(bytes) {
                    Some(n) => Value::Integer(n),
                    None => Value::Float(number.to_f64(bytes)),
                },
                None => Value::Bytes(bytes.to_vec()),
            },
            Class::Text { pad, .. } => Value::Text(text(unpad(bytes, *pad))),
            Class::Opaque { .. } => Value::Bytes(bytes.to_vec()),
            Class::Compound(members) => Value::Compound(
                members
                    .iter()
                    .map(|m| {
                        let part = bytes.get(m.offset..m.offset + m.datatype.size).unwrap_or_default();
                        Ok((m.name.clone(), self.value_of(&m.datatype, part)?))
                    })
                    .collect::<Result<_>>()?,
            ),
            Class::Enum { base, members } => {
                let name = members.iter().find(|(_, value)| value == bytes).map(|(name, _)| name.clone());
                let value = number(base).and_then(|n| n.to_integer(bytes));
                Value::Enum(value.unwrap_or_default(), name)
            }
            Class::Array { base, .. } => Value::List(list(base, bytes)?),
            Class::Sequence(base) => Value::List(list(base, self.variable(bytes, base.size)?)?),
            Class::VarText { .. } if self.is_unset(bytes)? => Value::Unset,
            Class::VarText { pad, .. } => Value::Text(text(unpad(self.variable(bytes, 1)?, *pad))),
            Class::Complex(base) => {
                let (re, im) = bytes.split_at_checked(base.size).unwrap_or_default();
                match number(base) {
                    Some(number) => Value::Complex(number.to_f64(re), number.to_f64(im)),
                    None => Value::Bytes(bytes.to_vec()),
                }
            }
            Class::Reference(ReferenceKind::Object) => {
                // Address zero is what a reference nobody set holds.
                Value::Object(self.shared.cursor(bytes).address()?.filter(|&at| at != 0))
            }
            Class::Reference(ReferenceKind::Region) => {
                let mut c = self.shared.cursor(bytes);
                match heap_id(&mut c)? {
                    Some((address, index)) => {
                        let mut c = self.shared.cursor(self.heap.get(address, index)?);
                        Value::Region { object: c.address()?, region: Region::parse(&mut c)? }
                    }
                    None => Value::Region { object: None, region: Region::None },
                }
            }
            Class::Reference(_) => self.revised_reference(bytes)?,
        })
    }

    /// A reference as HDF5 1.12 and later write them.
    fn revised_reference(&self, bytes: &[u8]) -> Result<Value> {
        let mut c = self.shared.cursor(bytes);
        let (kind, flags) = (c.u8()?, c.u8()?);
        let elsewhere = flags & 1 != 0;
        if kind == 0 {
            return Ok(Value::Object(None));
        }
        if let Some((address, index, len)) = revised_place(&self.shared, bytes)? {
            let block = self.heap.get(address, index)?;
            c = self.shared.cursor(block.get(..len).unwrap_or(block));
        }
        // The object's token is its address, with zeros after it.
        let token = usize::from(c.u8()?);
        let width = token.min(8);
        let object = c.uint(width)?;
        c.skip(token - width)?;
        let name = |c: &mut Cursor<'_>| {
            let len = c.u16()?;
            Ok::<_, Error>(text(c.bytes(len.into())?))
        };
        let file = if elsewhere { Some(name(&mut c)?) } else { None };
        let value = match kind {
            2 => Value::Object(Some(object)),
            3 => {
                // The selection's length and rank.
                c.skip(8)?;
                Value::Region { object: Some(object), region: Region::parse(&mut c)? }
            }
            4 => Value::Attribute { object, name: name(&mut c)? },
            _ => return Err(Error::Unsupported(format!("a reference of type {kind}"))),
        };
        Ok(match file {
            Some(file) => Value::Elsewhere { file, reference: Box::new(value) },
            None => value,
        })
    }

    /// Whether a variable-length element has no place in the heap.
    fn is_unset(&self, bytes: &[u8]) -> Result<bool> {
        let mut c = self.shared.cursor(bytes);
        c.u32()?;
        Ok(heap_id(&mut c)?.is_none())
    }

    /// The bytes of a variable-length element.
    fn variable(&self, bytes: &[u8], size: usize) -> Result<&[u8]> {
        let mut c = self.shared.cursor(bytes);
        let len = c.u32()? as usize;
        match heap_id(&mut c)? {
            Some((address, index)) if len > 0 => {
                let object = self.heap.get(address, index)?;
                let wanted = len.checked_mul(size).and_then(|len| object.get(..len));
                wanted.ok_or_else(|| Error::Format("a variable-length value is longer than its storage".into()))
            }
            _ => Ok(&[]),
        }
    }
}

/// A place in the global heap; none for nowhere.
fn heap_id(c: &mut Cursor<'_>) -> Result<Option<(u64, u32)>> {
    let address = c.address()?;
    let index = c.u32()?;
    Ok(address.filter(|&at| at != 0).map(|at| (at, index)))
}

/// Where the rest of a revised reference is, with its length; none for one that is all in place.
fn revised_place(shared: &Shared, bytes: &[u8]) -> Result<Option<(u64, u32, usize)>> {
    let mut c = shared.cursor(bytes);
    let (kind, flags) = (c.u8()?, c.u8()?);
    if kind == 0 || kind == 2 && flags & 1 == 0 {
        return Ok(None);
    }
    let len = c.u32()? as usize;
    Ok(heap_id(&mut c)?.map(|(address, index)| (address, index, len)))
}

/// Loads what elements point at in the global heap, and what that points at in turn.
fn load_heap(shared: &Shared, src: &dyn Source, datatype: &Datatype, elements: &[&[u8]], heap: &mut GlobalHeap) -> Result<()> {
    if !points_at_heap(datatype) {
        return Ok(());
    }
    match &datatype.class {
        Class::Compound(members) => {
            for member in members.iter().filter(|m| points_at_heap(&m.datatype)) {
                let parts: Vec<&[u8]> = elements
                    .iter()
                    .flat_map(|bytes| bytes.chunks_exact(datatype.size))
                    .filter_map(|element| element.get(member.offset..member.offset + member.datatype.size))
                    .collect();
                load_heap(shared, src, &member.datatype, &parts, heap)?;
            }
            Ok(())
        }
        Class::Array { base, .. } => load_heap(shared, src, base, elements, heap),
        Class::Sequence(_) | Class::VarText { .. } | Class::Reference(_) => {
            let is_reference = matches!(datatype.class, Class::Reference(_));
            let is_revised = is_reference && datatype.class != Class::Reference(ReferenceKind::Region);
            let mut places = Vec::new();
            for element in elements.iter().flat_map(|bytes| bytes.chunks_exact(datatype.size)) {
                if is_revised {
                    places.extend(revised_place(shared, element)?);
                    continue;
                }
                let mut c = shared.cursor(element);
                let len = if is_reference { 1 } else { c.u32()? };
                if let Some((address, index)) = heap_id(&mut c)?.filter(|_| len > 0) {
                    places.push((address, index, len as usize));
                }
            }
            let mut addresses: Vec<u64> = places.iter().map(|p| p.0).collect();
            addresses.dedup();
            heap.load(shared, src, &addresses)?;
            if let Class::Sequence(base) = &datatype.class
                && points_at_heap(base)
            {
                let mut inner = Vec::new();
                for (address, index, len) in places {
                    let object = heap.get(address, index)?;
                    inner.push(object.get(..len.saturating_mul(base.size)).unwrap_or(object).to_vec());
                }
                let inner: Vec<&[u8]> = inner.iter().map(Vec::as_slice).collect();
                load_heap(shared, src, base, &inner, heap)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub(crate) fn points_at_heap(datatype: &Datatype) -> bool {
    match &datatype.class {
        Class::Reference(kind) => *kind != ReferenceKind::Object,
        Class::Sequence(_) | Class::VarText { .. } => true,
        Class::Array { base, .. } => points_at_heap(base),
        Class::Compound(members) => members.iter().any(|m| points_at_heap(&m.datatype)),
        _ => false,
    }
}

fn holds_text(datatype: &Datatype) -> bool {
    match &datatype.class {
        Class::Text { .. } | Class::VarText { .. } => true,
        Class::Sequence(base) | Class::Array { base, .. } => holds_text(base),
        Class::Compound(members) => members.iter().any(|m| holds_text(&m.datatype)),
        _ => false,
    }
}

fn unpad(bytes: &[u8], pad: StringPad) -> &[u8] {
    let end = match pad {
        StringPad::NullTerminated | StringPad::NullPadded => bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()),
        StringPad::SpacePadded => bytes.iter().rposition(|&b| b != b' ').map_or(0, |at| at + 1),
    };
    bytes.get(..end).unwrap_or(bytes)
}

fn not_numbers(datatype: &Datatype) -> Error {
    let what = match &datatype.class {
        Class::Text { .. } | Class::VarText { .. } => "text",
        Class::Compound(_) => "compound values",
        Class::Sequence(_) | Class::Array { .. } => "lists",
        Class::Reference(_) => "references",
        Class::Opaque { .. } => "opaque bytes",
        Class::Complex(_) => "complex numbers",
        _ => "numbers of more than 16 bytes",
    };
    Error::Unsupported(format!("the values are {what}, not plain numbers"))
}

/// The numeric types a machine has.
enum Plain {
    Signed,
    Unsigned,
    Float,
}

/// A datatype whose elements are numbers.
#[derive(Clone, Copy)]
pub(crate) struct Number<'a>(&'a Class);

pub(crate) fn number(datatype: &Datatype) -> Option<Number<'_>> {
    if datatype.size > MAX_NUMBER {
        // A wider integer is still read when its digits are in its lowest bytes.
        return match &datatype.class {
            class @ Class::Fixed { offset, precision, .. } => {
                (usize::from(*offset) + usize::from(*precision) <= 8 * MAX_NUMBER).then_some(Number(class))
            }
            _ => None,
        };
    }
    match &datatype.class {
        class @ (Class::Fixed { .. } | Class::Float(_) | Class::Time { .. } | Class::Bitfield { .. }) => Some(Number(class)),
        Class::Enum { base, .. } if base.size == datatype.size && !matches!(base.class, Class::Enum { .. }) => number(base),
        _ => None,
    }
}

impl Number<'_> {
    fn order(self) -> Order {
        match self.0 {
            Class::Fixed { order, .. } | Class::Time { order, .. } | Class::Bitfield { order, .. } => *order,
            Class::Float(layout) => layout.order,
            _ => Order::Little,
        }
    }

    /// The machine's type with the same layout, bytes aside.
    fn plain(self, size: usize) -> Option<Plain> {
        let bits = size * 8;
        match self.0 {
            Class::Fixed { signed, offset: 0, precision, .. } if usize::from(*precision) == bits => {
                Some(if *signed { Plain::Signed } else { Plain::Unsigned })
            }
            Class::Float(f) if f.offset == 0 && usize::from(f.precision) == bits && f.mantissa == 0 => {
                let parts = (f.sign, f.exponent, f.exponent_size, f.mantissa_size, f.bias);
                let ieee = matches!(parts, (31, 23, 8, 23, 127) | (63, 52, 11, 52, 1023));
                (ieee && f.normalization == Normalization::Implied).then_some(Plain::Float)
            }
            _ => None,
        }
    }

    pub fn to_integer(self, bytes: &[u8]) -> Option<i128> {
        match self.0 {
            Class::Fixed { order, signed, offset, precision, .. } => {
                Some(convert::integer(convert::load(bytes, *order), *offset, *precision, *signed))
            }
            Class::Bitfield { order, offset, precision, .. } => {
                Some(convert::integer(convert::load(bytes, *order), *offset, *precision, false))
            }
            Class::Time { order, precision } => Some(convert::integer(convert::load(bytes, *order), 0, *precision, true)),
            _ => None,
        }
    }

    pub fn to_f64(self, bytes: &[u8]) -> f64 {
        match self.0 {
            Class::Float(layout) => convert::float(convert::load(bytes, layout.order), layout),
            _ => self.to_integer(bytes).unwrap_or_default() as f64,
        }
    }
}

/// Turns elements of one numeric type into another, as HDF5 does: a number past the new type's
/// ends becomes the end.
pub(crate) fn converter<'a>(from: &'a Datatype, to: &'a Datatype) -> Result<Box<dyn Fn(&[u8], &mut [u8]) + 'a>> {
    let unsupported = || Error::Unsupported("a virtual dataset whose type its sources' can't be turned into".into());
    if let (Class::Text { pad: a, .. }, Class::Text { pad: b, .. }) = (&from.class, &to.class)
        && a == b
    {
        let blank = if *a == StringPad::SpacePadded { b' ' } else { 0 };
        return Ok(Box::new(move |from, to| {
            to.fill(blank);
            to.iter_mut().zip(from).for_each(|(to, from)| *to = *from);
        }));
    }
    let source = number(from).ok_or_else(unsupported)?;
    let target = number(to).ok_or_else(unsupported)?;
    let order = target.order();
    let put = move |n: u128, to: &mut [u8]| {
        to.iter_mut().zip(n.to_le_bytes()).for_each(|(to, byte)| *to = byte);
        match order {
            Order::Little => {}
            Order::Big => to.reverse(),
            Order::Vax => {
                to.reverse();
                to.chunks_mut(2).for_each(<[u8]>::reverse);
            }
        }
    };
    match (target.plain(to.size), to.size) {
        (Some(Plain::Float), 4) => Ok(Box::new(move |from, to| put((source.to_f64(from) as f32).to_bits().into(), to))),
        (Some(Plain::Float), _) => Ok(Box::new(move |from, to| put(source.to_f64(from).to_bits().into(), to))),
        (Some(plain), size) => {
            let bits = 8 * size as u32;
            let (low, high) = match plain {
                Plain::Signed => (i128::MIN >> (128 - bits), i128::MAX >> (128 - bits)),
                _ if bits > 127 => (0, i128::MAX),
                _ => (0, (1 << bits) - 1),
            };
            Ok(Box::new(move |from, to| {
                let n = source.to_integer(from).unwrap_or_else(|| source.to_f64(from) as i128);
                put(n.clamp(low, high) as u128, to);
            }))
        }
        (None, _) => Err(unsupported()),
    }
}
