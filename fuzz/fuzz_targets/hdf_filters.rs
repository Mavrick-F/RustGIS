//! Each filter on its own. The input: which filter, how many parameters, the length it should give
//! (3 bytes), the parameters (4 bytes each), then the compressed bytes.
#![no_main]

use std::borrow::Cow;

use libfuzzer_sys::fuzz_target;
use rustgis_hdf::filters;

const IDS: [u16; 15] = [1, 2, 3, 4, 5, 6, 307, 32000, 32001, 32003, 32004, 32008, 32015, 32022, 32023];
const LIMIT: usize = 1 << 24;

fuzz_target!(|data: &[u8]| {
    let Some((&[id, count, a, b, c], rest)) = data.split_first_chunk() else { return };
    let id = IDS[usize::from(id) % IDS.len()];
    let expected = u32::from_le_bytes([a, b, c, 0]) as usize;
    let count = usize::from(count % 40).min(rest.len() / 4);
    let (client, input) = rest.split_at(count * 4);
    let client: Vec<u32> = client.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    if let Ok(out) = filters::apply(id, &client, Cow::Borrowed(input), expected, LIMIT) {
        assert!(out.len() <= LIMIT, "filter {id} gave {} bytes, over the limit", out.len());
    }
});
