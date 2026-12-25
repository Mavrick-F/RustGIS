//! Values read from a file, in the file's own type until they are asked for in another.

use std::sync::Arc;

use super::bytes::{Cursor, text};
use super::convert::{self, MAX_NUMBER, Order};
use super::datatype::{Class, Datatype, Normalization, ReferenceKind, StringPad};
use super::file::Shared;
use super::heap::GlobalHeap;
use crate::{Error, Result, Source};

/// The elements a read returned.
#[derive(Debug, Clone)]
pub struct Values {
    shared: Arc<Shared>,
    datatype: Arc<Datatype>,
    shape: Vec<u64>,
    bytes: Vec<u8>,
    heap: GlobalHeap,
}

/// One element, taken apart.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Integer(i128),
    Float(f64),
    Text(String),
    /// Opaque bytes, or numbers this reader has no form for.
    Bytes(Vec<u8>),
    /// A value of an enumeration, and its name when it has one.
    Enum(i128, Option<String>),
    Compound(Vec<(String, Value)>),
    List(Vec<Value>),
    Complex(f64, f64),
    /// The object at an address; none for a reference to nothing.
    Object(Option<u64>),
    /// A part of a dataset, with the selection as the file encodes it.
    Region {
        object: Option<u64>,
        selection: Vec<u8>,
    },
}

impl Values {
    /// Takes elements as the file stores them, and reads the variable-length parts they point at.
    pub(crate) fn load(shared: &Arc<Shared>, src: &dyn Source, datatype: Arc<Datatype>, shape: Vec<u64>, bytes: Vec<u8>) -> Result<Self> {
        let mut heap = GlobalHeap::default();
        load_heap(shared, src, &datatype, &[&bytes], &mut heap)?;
        Ok(Self { shared: shared.clone(), datatype, shape, bytes, heap })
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

    /// The elements of numbers with their bytes in little-endian order. Text and opaque elements
    /// are as they are; types made of others are an error.
    pub fn to_le_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = self.bytes.clone();
        let size = self.datatype.size;
        match number(&self.datatype).map(|n| n.order()) {
            Some(Order::Big) => bytes.chunks_exact_mut(size).for_each(<[u8]>::reverse),
            Some(Order::Vax) => {
                for element in bytes.chunks_exact_mut(size) {
                    element.reverse();
                    element.as_chunks_mut::<2>().0.iter_mut().for_each(|pair| pair.reverse());
                }
            }
            Some(Order::Little) => {}
            None if matches!(self.datatype.class, Class::Text { .. } | Class::Opaque { .. }) => {}
            None => return Err(not_numbers(&self.datatype)),
        }
        Ok(bytes)
    }

    /// The elements as 64-bit floating-point numbers: the nearest one where a number has more
    /// digits. Enumerations and bit fields count as integers.
    pub fn to_f64(&self) -> Result<Vec<f64>> {
        let number = number(&self.datatype).ok_or_else(|| not_numbers(&self.datatype))?;
        macro_rules! fast {
            ($type:ty, $read:ident) => {
                self.bytes.as_chunks().0.iter().map(|b| <$type>::$read(*b) as f64).collect()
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
            _ => self.elements().map(|element| number.to_f64(element)).collect(),
        })
    }

    /// The elements as integers, exactly. An error for floating-point numbers.
    pub fn to_i128(&self) -> Result<Vec<i128>> {
        let number = number(&self.datatype).ok_or_else(|| not_numbers(&self.datatype))?;
        self.elements()
            .map(|element| {
                number.to_integer(element).ok_or_else(|| Error::Unsupported("the values are floating-point numbers, not integers".into()))
            })
            .collect()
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
            Class::Text { pad, .. } => Value::Text(unpad(bytes, *pad)),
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
            Class::VarText { pad, .. } => Value::Text(unpad(self.variable(bytes, 1)?, *pad)),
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
                        Value::Region { object: c.address()?, selection: c.rest().to_vec() }
                    }
                    None => Value::Region { object: None, selection: Vec::new() },
                }
            }
            Class::Reference(_) => Value::Bytes(bytes.to_vec()),
        })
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
            let mut places = Vec::new();
            for element in elements.iter().flat_map(|bytes| bytes.chunks_exact(datatype.size)) {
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

fn points_at_heap(datatype: &Datatype) -> bool {
    match &datatype.class {
        Class::Sequence(_) | Class::VarText { .. } | Class::Reference(ReferenceKind::Region) => true,
        Class::Array { base, .. } => points_at_heap(base),
        Class::Compound(members) => members.iter().any(|m| points_at_heap(&m.datatype)),
        _ => false,
    }
}

fn unpad(bytes: &[u8], pad: StringPad) -> String {
    let end = match pad {
        StringPad::NullTerminated | StringPad::NullPadded => bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()),
        StringPad::SpacePadded => bytes.iter().rposition(|&b| b != b' ').map_or(0, |at| at + 1),
    };
    text(bytes.get(..end).unwrap_or(bytes))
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
        return None;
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
