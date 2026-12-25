//! Stand-in until the filters module lands: deflate and shuffle only.

use std::borrow::Cow;

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    pub id: u16,
    pub name: String,
    pub optional: bool,
    pub client: Vec<u32>,
}

pub fn decode<'a>(filters: &[Filter], mask: u32, input: Cow<'a, [u8]>, expected: usize, limit: usize) -> Result<Cow<'a, [u8]>> {
    let mut data = input;
    for (n, filter) in filters.iter().enumerate().rev() {
        if mask >> n & 1 != 0 {
            continue;
        }
        data = match filter.id {
            1 => Cow::Owned(
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, limit)
                    .map_err(|_| Error::Format("a chunk's deflate data is damaged".into()))?,
            ),
            2 => Cow::Owned(unshuffle(&data, filter.client.first().map_or(1, |&n| n as usize))),
            3 => match data {
                Cow::Borrowed(b) => Cow::Borrowed(b.get(..b.len().saturating_sub(4)).unwrap_or(b)),
                Cow::Owned(mut b) => {
                    b.truncate(b.len().saturating_sub(4));
                    Cow::Owned(b)
                }
            },
            id => return Err(Error::Unsupported(format!("filter {id} ({})", filter.name))),
        };
    }
    if data.len() == expected { Ok(data) } else { Err(Error::Format("a chunk has the wrong size".into())) }
}

fn unshuffle(data: &[u8], size: usize) -> Vec<u8> {
    let count = data.len() / size.max(1);
    if size < 2 || count < 2 {
        return data.to_vec();
    }
    let mut out = data.to_vec();
    for (b, plane) in data.chunks_exact(count).take(size).enumerate() {
        out.iter_mut().skip(b).step_by(size).zip(plane).for_each(|(o, &v)| *o = v);
    }
    out
}
