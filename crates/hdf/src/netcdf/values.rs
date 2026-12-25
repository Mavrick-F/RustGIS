//! NetCDF's types, and the values of a variable or attribute.

use std::borrow::Cow;

use crate::hdf5::Value;
use crate::{Error, Result};

/// The type of a variable's or attribute's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    /// Signed, 8 bits.
    Byte,
    /// A byte of text.
    Char,
    /// Signed, 16 bits.
    Short,
    /// Signed, 32 bits.
    Int,
    Float,
    Double,
    UByte,
    UShort,
    UInt,
    Int64,
    UInt64,
    /// Text of any length.
    String,
    /// A type the file defines: an index into [`File::types`](super::File::types).
    User(usize),
}

impl Type {
    pub(crate) fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::Byte,
            2 => Self::Char,
            3 => Self::Short,
            4 => Self::Int,
            5 => Self::Float,
            6 => Self::Double,
            7 => Self::UByte,
            8 => Self::UShort,
            9 => Self::UInt,
            10 => Self::Int64,
            11 => Self::UInt64,
            12 => Self::String,
            _ => return None,
        })
    }

    /// The name NetCDF's text form (CDL) uses; empty for a type the file defines.
    pub fn name(self) -> &'static str {
        match self {
            Self::Byte => "byte",
            Self::Char => "char",
            Self::Short => "short",
            Self::Int => "int",
            Self::Float => "float",
            Self::Double => "double",
            Self::UByte => "ubyte",
            Self::UShort => "ushort",
            Self::UInt => "uint",
            Self::Int64 => "int64",
            Self::UInt64 => "uint64",
            Self::String => "string",
            Self::User(_) => "",
        }
    }

    /// Bytes a number or character takes; 0 for text and the file's own types.
    pub fn size(self) -> usize {
        match self {
            Self::Byte | Self::Char | Self::UByte => 1,
            Self::Short | Self::UShort => 2,
            Self::Int | Self::Float | Self::UInt => 4,
            Self::Double | Self::Int64 | Self::UInt64 => 8,
            Self::String | Self::User(_) => 0,
        }
    }

    pub fn is_number(self) -> bool {
        !matches!(self, Self::Char | Self::String | Self::User(_))
    }

    pub fn is_float(self) -> bool {
        matches!(self, Self::Float | Self::Double)
    }

    /// What unwritten values read as when nothing else is said. None for the file's own types.
    pub fn default_fill(self) -> Option<Values> {
        Some(match self {
            Self::Byte => Values::Byte(vec![-127]),
            Self::Char => Values::Char(vec![0]),
            Self::Short => Values::Short(vec![-32767]),
            Self::Int => Values::Int(vec![-2_147_483_647]),
            Self::Float => Values::Float(vec![FILL_FLOAT as f32]),
            Self::Double => Values::Double(vec![FILL_FLOAT]),
            Self::UByte => Values::UByte(vec![255]),
            Self::UShort => Values::UShort(vec![65535]),
            Self::UInt => Values::UInt(vec![u32::MAX]),
            Self::Int64 => Values::Int64(vec![-9_223_372_036_854_775_806]),
            Self::UInt64 => Values::UInt64(vec![u64::MAX - 1]),
            Self::String => Values::String(vec![Some(String::new())]),
            Self::User(_) => return None,
        })
    }
}

fn no_memory(count: usize) -> Error {
    Error::TooLarge(format!("not enough memory for {count} values"))
}

/// 15 times 2 to the power of 119, exactly.
const FILL_FLOAT: f64 = 9.969_209_968_386_869e36;

/// Values in the machine's own form, in the order of the file with the last dimension fastest.
#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    Byte(Vec<i8>),
    /// Bytes of text, as the file has them.
    Char(Vec<u8>),
    Short(Vec<i16>),
    Int(Vec<i32>),
    Float(Vec<f32>),
    Double(Vec<f64>),
    UByte(Vec<u8>),
    UShort(Vec<u16>),
    UInt(Vec<u32>),
    Int64(Vec<i64>),
    UInt64(Vec<u64>),
    /// Texts; none for one that was never set.
    String(Vec<Option<String>>),
    /// Values of a type the file defines.
    User(Vec<Value>),
}

/// Runs `$body` with `$v` as the vector inside, whichever it is.
macro_rules! each {
    ($values:expr, $v:ident => $body:expr) => {
        match $values {
            Values::Byte($v) => $body,
            Values::Char($v) => $body,
            Values::Short($v) => $body,
            Values::Int($v) => $body,
            Values::Float($v) => $body,
            Values::Double($v) => $body,
            Values::UByte($v) => $body,
            Values::UShort($v) => $body,
            Values::UInt($v) => $body,
            Values::Int64($v) => $body,
            Values::UInt64($v) => $body,
            Values::String($v) => $body,
            Values::User($v) => $body,
        }
    };
}

impl Values {
    /// No values, of a type.
    pub(crate) fn none_of(datatype: Type) -> Self {
        match datatype {
            Type::Byte => Self::Byte(Vec::new()),
            Type::Char => Self::Char(Vec::new()),
            Type::Short => Self::Short(Vec::new()),
            Type::Int => Self::Int(Vec::new()),
            Type::Float => Self::Float(Vec::new()),
            Type::Double => Self::Double(Vec::new()),
            Type::UByte => Self::UByte(Vec::new()),
            Type::UShort => Self::UShort(Vec::new()),
            Type::UInt => Self::UInt(Vec::new()),
            Type::Int64 => Self::Int64(Vec::new()),
            Type::UInt64 => Self::UInt64(Vec::new()),
            Type::String => Self::String(Vec::new()),
            Type::User(_) => Self::User(Vec::new()),
        }
    }

    /// Adds the numbers or characters in `bytes`, one of every `step`. Bytes past the last whole
    /// value are left out.
    pub(crate) fn extend_bytes(&mut self, bytes: &[u8], big_endian: bool, step: usize) {
        macro_rules! numbers {
            ($to:expr, $type:ty) => {{
                let bytes = bytes.as_chunks().0.iter();
                match (big_endian, step) {
                    (true, 1) => $to.extend(bytes.map(|b| <$type>::from_be_bytes(*b))),
                    (false, 1) => $to.extend(bytes.map(|b| <$type>::from_le_bytes(*b))),
                    (true, _) => $to.extend(bytes.step_by(step).map(|b| <$type>::from_be_bytes(*b))),
                    (false, _) => $to.extend(bytes.step_by(step).map(|b| <$type>::from_le_bytes(*b))),
                }
            }};
        }
        match self {
            Self::Byte(to) => numbers!(to, i8),
            Self::Char(to) | Self::UByte(to) => numbers!(to, u8),
            Self::Short(to) => numbers!(to, i16),
            Self::Int(to) => numbers!(to, i32),
            Self::Float(to) => numbers!(to, f32),
            Self::Double(to) => numbers!(to, f64),
            Self::UShort(to) => numbers!(to, u16),
            Self::UInt(to) => numbers!(to, u32),
            Self::Int64(to) => numbers!(to, i64),
            Self::UInt64(to) => numbers!(to, u64),
            Self::String(_) | Self::User(_) => {}
        }
    }

    /// Adds values of the same type; others are left out.
    pub(crate) fn append(&mut self, more: Self) {
        match (self, more) {
            (Self::Byte(to), Self::Byte(mut from)) => to.append(&mut from),
            (Self::Char(to), Self::Char(mut from)) => to.append(&mut from),
            (Self::Short(to), Self::Short(mut from)) => to.append(&mut from),
            (Self::Int(to), Self::Int(mut from)) => to.append(&mut from),
            (Self::Float(to), Self::Float(mut from)) => to.append(&mut from),
            (Self::Double(to), Self::Double(mut from)) => to.append(&mut from),
            (Self::UByte(to), Self::UByte(mut from)) => to.append(&mut from),
            (Self::UShort(to), Self::UShort(mut from)) => to.append(&mut from),
            (Self::UInt(to), Self::UInt(mut from)) => to.append(&mut from),
            (Self::Int64(to), Self::Int64(mut from)) => to.append(&mut from),
            (Self::UInt64(to), Self::UInt64(mut from)) => to.append(&mut from),
            (Self::String(to), Self::String(mut from)) => to.append(&mut from),
            (Self::User(to), Self::User(mut from)) => to.append(&mut from),
            _ => {}
        }
    }

    /// Makes room for `count` more values, or fails when there is no memory for them.
    pub(crate) fn reserve(&mut self, count: usize) -> Result<()> {
        let result = each!(self, v => v.try_reserve_exact(count));
        result.map_err(|_| no_memory(count))
    }

    /// Integers in a type at least as wide as they are.
    pub(crate) fn from_integers(datatype: Type, numbers: impl Iterator<Item = i128>) -> Self {
        match datatype {
            Type::Byte => Self::Byte(numbers.map(|n| n as i8).collect()),
            Type::Char => Self::Char(numbers.map(|n| n as u8).collect()),
            Type::Short => Self::Short(numbers.map(|n| n as i16).collect()),
            Type::Int => Self::Int(numbers.map(|n| n as i32).collect()),
            Type::Float => Self::Float(numbers.map(|n| n as f32).collect()),
            Type::Double => Self::Double(numbers.map(|n| n as f64).collect()),
            Type::UByte => Self::UByte(numbers.map(|n| n as u8).collect()),
            Type::UShort => Self::UShort(numbers.map(|n| n as u16).collect()),
            Type::UInt => Self::UInt(numbers.map(|n| n as u32).collect()),
            Type::Int64 => Self::Int64(numbers.map(|n| n as i64).collect()),
            Type::UInt64 => Self::UInt64(numbers.map(|n| n as u64).collect()),
            Type::String => Self::String(Vec::new()),
            Type::User(_) => Self::User(Vec::new()),
        }
    }

    pub fn len(&self) -> usize {
        each!(self, v => v.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Integers as they are; none for other types.
    pub(crate) fn integers(&self) -> Option<Vec<i128>> {
        macro_rules! wide {
            ($($variant:ident)*) => {
                match self {
                    $(Self::$variant(v) => Some(v.iter().map(|&n| i128::from(n)).collect()),)*
                    _ => None,
                }
            };
        }
        wide!(Byte UByte Short UShort Int UInt Int64 UInt64)
    }

    /// The numbers as 64-bit floating-point ones: the nearest for a 64-bit integer that needs
    /// more digits. None for text, characters and the file's own types.
    pub fn to_f64(&self) -> Option<Vec<f64>> {
        macro_rules! numbers {
            ($v:expr) => {
                $v.iter().map(|&n| n as f64).collect()
            };
        }
        Some(match self {
            Self::Byte(v) => numbers!(v),
            Self::Short(v) => numbers!(v),
            Self::Int(v) => numbers!(v),
            Self::Float(v) => numbers!(v),
            Self::Double(v) => v.clone(),
            Self::UByte(v) => numbers!(v),
            Self::UShort(v) => numbers!(v),
            Self::UInt(v) => numbers!(v),
            Self::Int64(v) => numbers!(v),
            Self::UInt64(v) => numbers!(v),
            Self::Char(_) | Self::String(_) | Self::User(_) => return None,
        })
    }

    /// The first number.
    pub fn first_f64(&self) -> Option<f64> {
        match self {
            Self::Byte(v) => v.first().map(|&n| n.into()),
            Self::Short(v) => v.first().map(|&n| n.into()),
            Self::Int(v) => v.first().map(|&n| n.into()),
            Self::Float(v) => v.first().map(|&n| n.into()),
            Self::Double(v) => v.first().copied(),
            Self::UByte(v) => v.first().map(|&n| n.into()),
            Self::UShort(v) => v.first().map(|&n| n.into()),
            Self::UInt(v) => v.first().map(|&n| n.into()),
            Self::Int64(v) => v.first().map(|&n| n as f64),
            Self::UInt64(v) => v.first().map(|&n| n as f64),
            Self::Char(_) | Self::String(_) | Self::User(_) => None,
        }
    }

    /// The text of characters, up to the zeros that pad them, or of a single string.
    pub fn text(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Char(bytes) => {
                let end = bytes.iter().rposition(|&b| b != 0).map_or(0, |at| at + 1);
                Some(String::from_utf8_lossy(bytes.get(..end).unwrap_or(bytes)))
            }
            Self::String(texts) => match texts.as_slice() {
                [text] => Some(Cow::Borrowed(text.as_deref().unwrap_or_default())),
                _ => None,
            },
            _ => None,
        }
    }

    /// The bytes of the first number or character.
    pub(crate) fn first_bytes(&self, big_endian: bool) -> Vec<u8> {
        self.bytes_of(1, big_endian)
    }

    /// The bytes of the first `count` numbers or characters.
    pub(crate) fn bytes_of(&self, count: usize, big_endian: bool) -> Vec<u8> {
        macro_rules! bytes {
            ($v:expr) => {
                $v.iter().take(count).flat_map(|n| if big_endian { n.to_be_bytes() } else { n.to_le_bytes() }).collect()
            };
        }
        match self {
            Self::Byte(v) => bytes!(v),
            Self::Char(v) | Self::UByte(v) => bytes!(v),
            Self::Short(v) => bytes!(v),
            Self::Int(v) => bytes!(v),
            Self::Float(v) => bytes!(v),
            Self::Double(v) => bytes!(v),
            Self::UShort(v) => bytes!(v),
            Self::UInt(v) => bytes!(v),
            Self::Int64(v) => bytes!(v),
            Self::UInt64(v) => bytes!(v),
            Self::String(_) | Self::User(_) => Vec::new(),
        }
    }

    /// `count` copies of the first value.
    pub(crate) fn repeated(&self, count: usize) -> Result<Self> {
        macro_rules! repeat {
            ($($variant:ident)*) => {
                match self {
                    $(Self::$variant(v) => {
                        let mut all = Vec::new();
                        if let Some(first) = v.first() {
                            all.try_reserve_exact(count).map_err(|_| no_memory(count))?;
                            all.resize(count, first.clone());
                        }
                        Ok(Self::$variant(all))
                    })*
                }
            };
        }
        repeat!(Byte Char Short Int Float Double UByte UShort UInt Int64 UInt64 String User)
    }

    /// Puts `part`, of shape `inner`, at the start of these values, of shape `outer`.
    pub(crate) fn overlay(&mut self, outer: &[u64], part: Self, inner: &[u64]) {
        macro_rules! copy {
            ($($variant:ident)*) => {
                match (self, part) {
                    $((Self::$variant(to), Self::$variant(from)) => overlay(to, outer, &from, inner),)*
                    _ => {}
                }
            };
        }
        copy!(Byte Char Short Int Float Double UByte UShort UInt Int64 UInt64 String User);
    }
}

fn overlay<T: Clone>(to: &mut [T], outer: &[u64], from: &[T], inner: &[u64]) {
    let (Some((&row, rows)), Some((&width, _))) = (inner.split_last(), outer.split_last()) else { return };
    let (row, width) = (row as usize, width as usize);
    if row == 0 {
        return;
    }
    let mut place = vec![0_u64; rows.len()];
    for part in from.chunks_exact(row) {
        let line = place.iter().zip(outer).fold(0_u64, |at, (&p, &len)| at.saturating_mul(len).saturating_add(p));
        let start = (line as usize).saturating_mul(width);
        if let Some(to) = to.get_mut(start..start.saturating_add(row)) {
            to.clone_from_slice(part);
        }
        for (p, &len) in place.iter_mut().zip(rows).rev() {
            *p += 1;
            if *p < len {
                break;
            }
            *p = 0;
        }
    }
}
