//! Reading fields out of a block of metadata, and the checksum HDF5 puts on them.

use crate::{Error, Result};

/// The widths of addresses and lengths, from the superblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Widths {
    pub offset: u8,
    pub length: u8,
}

/// A position in a block of metadata. Every read is checked.
#[derive(Clone)]
pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
    widths: Widths,
}

impl<'a> Cursor<'a> {
    pub fn new(bytes: &'a [u8], widths: Widths) -> Self {
        Self { bytes, at: 0, widths }
    }

    pub fn widths(&self) -> Widths {
        self.widths
    }

    pub fn with_widths(self, widths: Widths) -> Self {
        Self { widths, ..self }
    }

    pub fn position(&self) -> usize {
        self.at
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }

    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(len);
        let part = end.and_then(|end| self.bytes.get(self.at..end));
        match part {
            Some(part) => {
                self.at += len;
                Ok(part)
            }
            None => Err(Error::Format("a header is shorter than its fields".into())),
        }
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let rest = self.bytes.get(self.at..).unwrap_or_default();
        self.at = self.bytes.len();
        rest
    }

    pub fn skip(&mut self, len: usize) -> Result<()> {
        self.bytes(len).map(|_| ())
    }

    /// Moves on to the next multiple of `to` from the block's start, or to the block's end.
    pub fn align(&mut self, to: usize) {
        self.at = self.at.next_multiple_of(to).min(self.bytes.len());
    }

    /// An unsigned little-endian number of `len` bytes, 8 at most.
    pub fn uint(&mut self, len: usize) -> Result<u64> {
        Ok(uint_le(self.bytes(len)?))
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.uint(1)? as u8)
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(self.uint(2)? as u16)
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(self.uint(4)? as u32)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.uint(8)
    }

    /// A length, in the file's width for lengths.
    pub fn length(&mut self) -> Result<u64> {
        self.uint(self.widths.length.into())
    }

    /// An address, or none for the all-ones "undefined" one.
    pub fn address(&mut self) -> Result<Option<u64>> {
        let bytes = self.bytes(self.widths.offset.into())?;
        Ok((!bytes.iter().all(|&b| b == 0xff)).then(|| uint_le(bytes)))
    }

    /// The bytes up to a NUL, which is passed over.
    pub fn text(&mut self) -> Result<&'a [u8]> {
        let rest = self.bytes.get(self.at..).unwrap_or_default();
        match rest.iter().position(|&b| b == 0) {
            Some(end) => {
                self.at += end + 1;
                Ok(rest.get(..end).unwrap_or_default())
            }
            None => Err(Error::Format("a name in a header has no end".into())),
        }
    }

    pub fn expect(&mut self, signature: &[u8; 4]) -> Result<()> {
        if self.bytes(4)? == signature {
            Ok(())
        } else {
            Err(Error::Format(format!("a \"{}\" block doesn't start with its signature", String::from_utf8_lossy(signature))))
        }
    }

    pub fn version(&mut self, what: &str, known: u8) -> Result<()> {
        match self.u8()? {
            v if v == known => Ok(()),
            v => Err(Error::Unsupported(format!("{what} version {v} isn't one this reader knows"))),
        }
    }
}

pub(crate) fn uint_le(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).rev().fold(0, |n, &b| n << 8 | u64::from(b))
}

/// Text in UTF-8. What isn't is read as Latin-1, which has a character for every byte, so that
/// no two texts read the same; [`is_latin1`] says when.
pub(crate) fn text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}

pub(crate) fn is_latin1(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_err()
}

/// The bytes that [`text`] reads as `name` for not being UTF-8, when there are such bytes.
pub(crate) fn latin1_bytes(name: &str) -> Option<Vec<u8>> {
    let bytes = name.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect::<Option<Vec<u8>>>()?;
    is_latin1(&bytes).then_some(bytes)
}

/// How many bytes hold every number up to `max`.
pub(crate) fn width_of(max: u64) -> usize {
    ((64 - max.leading_zeros()) as usize).div_ceil(8).max(1)
}

/// Splits the checksum off the end of `block` and checks it.
pub(crate) fn checked<'a>(block: &'a [u8], what: &str) -> Result<&'a [u8]> {
    let Some((body, sum)) = block.split_last_chunk::<4>() else {
        return Err(Error::Format(format!("{what} is too short")));
    };
    // A fuzzer can't make a right one, and what is behind it needs fuzzing too.
    if lookup3(body) == u32::from_le_bytes(*sum) || cfg!(fuzzing) {
        Ok(body)
    } else {
        Err(Error::Format(format!("the checksum of {what} is wrong: the file is damaged")))
    }
}

/// Bob Jenkins' lookup3 hash (the public-domain "hashlittle", 2006) starting from zero, which
/// the specification names as the checksum of its metadata.
pub(crate) fn lookup3(data: &[u8]) -> u32 {
    let start = 0xdead_beef_u32.wrapping_add(data.len() as u32);
    let (mut a, mut b, mut c) = (start, start, start);
    let word = |part: &[u8], i: usize| uint_le(part.get(i * 4..).map_or(&[][..], |p| p.get(..4).unwrap_or(p))) as u32;
    let mut rest = data;
    while rest.len() > 12 {
        let (part, after) = rest.split_at(12);
        a = a.wrapping_add(word(part, 0));
        b = b.wrapping_add(word(part, 1));
        c = c.wrapping_add(word(part, 2));
        a = a.wrapping_sub(c) ^ c.rotate_left(4);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a) ^ a.rotate_left(6);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b) ^ b.rotate_left(8);
        b = b.wrapping_add(a);
        a = a.wrapping_sub(c) ^ c.rotate_left(16);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a) ^ a.rotate_left(19);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b) ^ b.rotate_left(4);
        b = b.wrapping_add(a);
        rest = after;
    }
    if rest.is_empty() {
        return c;
    }
    a = a.wrapping_add(word(rest, 0));
    b = b.wrapping_add(word(rest, 1));
    c = c.wrapping_add(word(rest, 2));
    c = (c ^ b).wrapping_sub(b.rotate_left(14));
    a = (a ^ c).wrapping_sub(c.rotate_left(11));
    b = (b ^ a).wrapping_sub(a.rotate_left(25));
    c = (c ^ b).wrapping_sub(b.rotate_left(16));
    a = (a ^ c).wrapping_sub(c.rotate_left(4));
    b = (b ^ a).wrapping_sub(a.rotate_left(14));
    (c ^ b).wrapping_sub(b.rotate_left(24))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup3_matches_its_published_values() {
        // From the self-test in Jenkins' lookup3.c.
        assert_eq!(lookup3(b""), 0xdead_beef);
        assert_eq!(lookup3(b"Four score and seven years ago"), 0x1777_0551);
    }

    #[test]
    fn widths_of_numbers() {
        assert_eq!([0, 1, 255, 256, 65535, 65536].map(width_of), [1, 1, 1, 2, 2, 3]);
        assert_eq!(width_of(u64::MAX), 8);
    }
}
