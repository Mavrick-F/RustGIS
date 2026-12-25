//! Datatypes: what the bytes of an element mean.

use super::bytes::{Cursor, is_latin1, text, width_of};
use super::convert::Order;
use crate::{Error, Result, format_error};

const MAX_DEPTH: u8 = 32;

/// The type of an element as the file stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct Datatype {
    /// Bytes an element takes in the file.
    pub size: usize,
    pub class: Class,
    /// The address of the named (committed) datatype this is, when it is one.
    pub committed: Option<u64>,
    /// Whether names of members in it aren't UTF-8, and are read as Latin-1.
    pub latin1_names: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Class {
    /// An integer: `precision` bits from bit `offset`.
    Fixed {
        order: Order,
        signed: bool,
        offset: u16,
        precision: u16,
        low_pad: bool,
        high_pad: bool,
    },
    Float(FloatLayout),
    Time {
        order: Order,
        precision: u16,
    },
    /// Text of a fixed length.
    Text {
        pad: StringPad,
        charset: Charset,
    },
    Bitfield {
        order: Order,
        offset: u16,
        precision: u16,
        low_pad: bool,
        high_pad: bool,
    },
    Opaque {
        tag: String,
    },
    Compound(Vec<Member>),
    Reference(ReferenceKind),
    /// Names for values of a base type, each value as the bytes of that type.
    Enum {
        base: Box<Datatype>,
        members: Vec<(String, Vec<u8>)>,
    },
    /// A list of its own length for every element.
    Sequence(Box<Datatype>),
    /// Text of its own length for every element.
    VarText {
        pad: StringPad,
        charset: Charset,
    },
    Array {
        shape: Vec<u32>,
        base: Box<Datatype>,
    },
    /// A real and an imaginary part, both of the base type (HDF5 2.0).
    Complex(Box<Datatype>),
}

/// Where a floating-point number's parts are, in bits from the lowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloatLayout {
    pub order: Order,
    pub offset: u16,
    pub precision: u16,
    pub sign: u8,
    pub exponent: u8,
    pub exponent_size: u8,
    pub mantissa: u8,
    pub mantissa_size: u8,
    pub bias: u32,
    pub normalization: Normalization,
    pub low_pad: bool,
    pub high_pad: bool,
    pub inner_pad: bool,
}

/// What the top bit of a mantissa is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Normalization {
    /// Stored, and either value.
    None,
    /// Stored, and always set but for zero.
    Set,
    /// Not stored, and taken as set.
    Implied,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub offset: usize,
    pub datatype: Datatype,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StringPad {
    NullTerminated,
    NullPadded,
    SpacePadded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charset {
    Ascii,
    Utf8,
    /// Neither, whatever the file says: read as Latin-1.
    Latin1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    /// The address of an object in this file.
    Object,
    /// A region of a dataset in this file.
    Region,
    /// The object, region and attribute references of HDF5 1.12.
    Object2,
    Region2,
    Attribute,
}

impl Datatype {
    pub(crate) fn parse(c: &mut Cursor<'_>) -> Result<Self> {
        parse(c, 0)
    }

    /// Whether elements hold references into the global heap.
    pub fn has_variable_length(&self) -> bool {
        match &self.class {
            Class::Sequence(_) | Class::VarText { .. } => true,
            Class::Array { base, .. } => base.has_variable_length(),
            Class::Compound(members) => members.iter().any(|m| m.datatype.has_variable_length()),
            _ => false,
        }
    }
}

fn parse(c: &mut Cursor<'_>, depth: u8) -> Result<Datatype> {
    if depth > MAX_DEPTH {
        return format_error("a datatype is nested too deeply");
    }
    let head = c.u8()?;
    let (version, class) = (head >> 4, head & 15);
    let flags = c.uint(3)? as u32;
    let size = c.u32()? as usize;
    if !(1..=5).contains(&version) {
        return Err(Error::Unsupported(format!("datatype version {version} isn't one this reader knows")));
    }
    if size == 0 {
        return format_error("a datatype has no size");
    }
    let mut found = false;
    let latin1 = &mut found;
    let bit = |n: u32| flags >> n & 1 != 0;
    let order = if bit(0) { Order::Big } else { Order::Little };
    let class = match class {
        0 => {
            let (offset, precision) = bits(c, size)?;
            Class::Fixed { order, signed: bit(3), offset, precision, low_pad: bit(1), high_pad: bit(2) }
        }
        1 => Class::Float(float(c, size, flags)?),
        2 => Class::Time { order, precision: c.u16()? },
        3 => Class::Text { pad: pad(flags & 15)?, charset: charset(flags >> 4 & 15)? },
        4 => {
            let (offset, precision) = bits(c, size)?;
            Class::Bitfield { order, offset, precision, low_pad: bit(1), high_pad: bit(2) }
        }
        5 => {
            let tag = c.bytes((flags & 0xff) as usize)?;
            Class::Opaque { tag: text(tag.split(|&b| b == 0).next().unwrap_or_default()) }
        }
        6 => Class::Compound(compound(c, version, size, flags & 0xffff, depth, latin1)?),
        7 => Class::Reference(match flags & 15 {
            0 => ReferenceKind::Object,
            1 => ReferenceKind::Region,
            2 => ReferenceKind::Object2,
            3 => ReferenceKind::Region2,
            4 => ReferenceKind::Attribute,
            kind => return Err(Error::Unsupported(format!("a reference of the unknown type {kind}"))),
        }),
        8 => {
            let base = parse(c, depth + 1)?;
            let count = flags & 0xffff;
            let names = (0..count).map(|_| name(c, version, latin1)).collect::<Result<Vec<String>>>()?;
            let members = names.into_iter().map(|name| Ok((name, c.bytes(base.size)?.to_vec()))).collect::<Result<Vec<_>>>()?;
            Class::Enum { base: Box::new(base), members }
        }
        9 => {
            let mut base = parse(c, depth + 1)?;
            // In a list, libhdf5 writes down the size a revised reference has in memory. The
            // elements still take what they do elsewhere: a header, a length and a heap ID.
            if matches!(base.class, Class::Reference(ReferenceKind::Object2 | ReferenceKind::Region2 | ReferenceKind::Attribute)) {
                base.size = 2 + 4 + usize::from(c.widths().offset) + 4;
            }
            match flags & 15 {
                0 => Class::Sequence(Box::new(base)),
                1 => Class::VarText { pad: pad(flags >> 4 & 15)?, charset: charset(flags >> 8 & 15)? },
                kind => return Err(Error::Unsupported(format!("a variable-length type of the unknown kind {kind}"))),
            }
        }
        10 => {
            let rank = c.u8()?;
            if version < 3 {
                c.skip(3)?;
            }
            let shape = (0..rank).map(|_| c.u32()).collect::<Result<Vec<u32>>>()?;
            if version < 3 {
                c.skip(4 * usize::from(rank))?;
            }
            array(shape, parse(c, depth + 1)?, size)?
        }
        11 => {
            let base = parse(c, depth + 1)?;
            if base.size.checked_mul(2) != Some(size) {
                return format_error("a complex number isn't two of its parts");
            }
            Class::Complex(Box::new(base))
        }
        class => return Err(Error::Unsupported(format!("datatype class {class} isn't one this reader knows"))),
    };
    let latin1_names = found
        || match &class {
            Class::Compound(members) => members.iter().any(|m| m.datatype.latin1_names),
            Class::Enum { base, .. } | Class::Sequence(base) | Class::Array { base, .. } | Class::Complex(base) => base.latin1_names,
            _ => false,
        };
    Ok(Datatype { size, class, committed: None, latin1_names })
}

fn array(shape: Vec<u32>, base: Datatype, size: usize) -> Result<Class> {
    let total = shape.iter().try_fold(base.size, |n, &d| n.checked_mul(d as usize));
    if total != Some(size) {
        return format_error("an array datatype isn't as large as its elements");
    }
    Ok(Class::Array { shape, base: Box::new(base) })
}

fn bits(c: &mut Cursor<'_>, size: usize) -> Result<(u16, u16)> {
    let (offset, precision) = (c.u16()?, c.u16()?);
    if precision == 0 || usize::from(offset) + usize::from(precision) > size.saturating_mul(8) {
        return format_error("a number's bits are outside its bytes");
    }
    Ok((offset, precision))
}

fn float(c: &mut Cursor<'_>, size: usize, flags: u32) -> Result<FloatLayout> {
    let (offset, precision) = bits(c, size)?;
    let bit = |n: u32| flags >> n & 1 != 0;
    let order = match (bit(6), bit(0)) {
        (false, false) => Order::Little,
        (false, true) => Order::Big,
        (true, true) => Order::Vax,
        (true, false) => return Err(Error::Unsupported("a floating-point type of an unknown byte order".into())),
    };
    let normalization = match flags >> 4 & 3 {
        0 => Normalization::None,
        1 => Normalization::Set,
        2 => Normalization::Implied,
        _ => return Err(Error::Unsupported("a floating-point type of an unknown normalization".into())),
    };
    let layout = FloatLayout {
        order,
        offset,
        precision,
        sign: (flags >> 8) as u8,
        exponent: c.u8()?,
        exponent_size: c.u8()?,
        mantissa: c.u8()?,
        mantissa_size: c.u8()?,
        bias: c.u32()?,
        normalization,
        low_pad: bit(1),
        high_pad: bit(2),
        inner_pad: bit(3),
    };
    let end = |at: u8, len: u8| u32::from(at) + u32::from(len);
    let last = end(layout.exponent, layout.exponent_size).max(end(layout.mantissa, layout.mantissa_size)).max(end(layout.sign, 1));
    if last as usize > size.saturating_mul(8) || !(1..=32).contains(&layout.exponent_size) || layout.mantissa_size == 0 {
        return format_error("a floating-point type's parts are outside its bytes");
    }
    Ok(layout)
}

fn pad(value: u32) -> Result<StringPad> {
    match value {
        0 => Ok(StringPad::NullTerminated),
        1 => Ok(StringPad::NullPadded),
        2 => Ok(StringPad::SpacePadded),
        _ => Err(Error::Unsupported(format!("text padded in the unknown way {value}"))),
    }
}

fn charset(value: u32) -> Result<Charset> {
    match value {
        0 => Ok(Charset::Ascii),
        1 => Ok(Charset::Utf8),
        _ => Err(Error::Unsupported(format!("text in the unknown character set {value}"))),
    }
}

/// A member's name. Before version 3 it's padded to 8 bytes.
/// Reads a member's name, and notes in `latin1` when it isn't UTF-8.
fn name(c: &mut Cursor<'_>, version: u8, latin1: &mut bool) -> Result<String> {
    let start = c.position();
    let bytes = c.text()?;
    *latin1 |= is_latin1(bytes);
    let name = text(bytes);
    if version < 3 {
        let len = c.position() - start;
        c.skip(len.next_multiple_of(8) - len)?;
    }
    Ok(name)
}

fn compound(c: &mut Cursor<'_>, version: u8, size: usize, count: u32, depth: u8, latin1: &mut bool) -> Result<Vec<Member>> {
    (0..count)
        .map(|_| {
            let name = name(c, version, latin1)?;
            let offset = if version < 3 { c.uint(4)? } else { c.uint(width_of(size as u64))? } as usize;
            let mut shape = Vec::new();
            if version == 1 {
                let rank = c.u8()?;
                c.skip(3 + 4 + 4)?;
                let sizes = (0..4).map(|_| c.u32()).collect::<Result<Vec<u32>>>()?;
                shape = sizes.into_iter().take(rank.into()).collect();
            }
            let mut datatype = parse(c, depth + 1)?;
            if !shape.is_empty() {
                let whole = shape.iter().try_fold(datatype.size, |n, &d| n.checked_mul(d as usize));
                let Some(whole) = whole else { return format_error("a member of a compound type is too large") };
                let latin1_names = datatype.latin1_names;
                datatype = Datatype { size: whole, class: array(shape, datatype, whole)?, committed: None, latin1_names };
            }
            if offset.checked_add(datatype.size).is_none_or(|end| end > size) {
                return format_error(format!("the member \"{name}\" is outside its compound type"));
            }
            Ok(Member { name, offset, datatype })
        })
        .collect()
}
