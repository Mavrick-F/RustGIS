use super::*;

mod vectors;

#[derive(Clone, Copy, Debug)]
enum Kind {
    U8,
    I16,
    I16Be,
    I32,
    /// Floats hold a quarter of the values.
    F32,
    F64,
}

fn sample(kind: Kind) -> Vec<u8> {
    (0..288u32)
        .map(|i| (i * i / 7 + i) % 97 + if i % 19 == 3 { 100 } else { 0 })
        .flat_map(|v| match kind {
            Kind::U8 => vec![v as u8],
            Kind::I16 => (v as i16).to_le_bytes().to_vec(),
            Kind::I16Be => (v as i16).to_be_bytes().to_vec(),
            Kind::I32 => v.to_le_bytes().to_vec(),
            Kind::F32 => (v as f32 / 4.0).to_le_bytes().to_vec(),
            Kind::F64 => (f64::from(v) / 4.0).to_le_bytes().to_vec(),
        })
        .collect()
}

fn unhex(text: &str) -> Vec<u8> {
    let digit = |c: u8| (c as char).to_digit(16).unwrap() as u8;
    text.as_bytes().chunks(2).map(|p| digit(p[0]) << 4 | digit(p[1])).collect()
}

fn run(id: u16, client: &[u32], input: &[u8], len: usize) -> Result<Vec<u8>> {
    apply(id, client, Cow::Borrowed(input), len, 1 << 16).map(Cow::into_owned)
}

/// xorshift, for damage that is the same on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }
}

#[test]
fn reads_chunks_other_programs_wrote() {
    for &(name, kind, id, client, packed) in vectors::VECTORS {
        let expected = sample(kind);
        assert_eq!(run(id, client, &unhex(packed), expected.len()), Ok(expected), "{name}");
    }
}

/// Damaged chunks and parameters give an error or other bytes, never a panic, and never more
/// than the limit.
#[test]
fn survives_damaged_chunks() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for &(name, kind, id, client, packed) in vectors::VECTORS {
        let (whole, len) = (unhex(packed), sample(kind).len());
        for cut in 0..whole.len() {
            if let Ok(out) = run(id, client, &whole[..cut], len) {
                assert!(out.len() <= 1 << 16, "{name}");
            }
        }
        for _ in 0..3000 {
            let (mut data, mut client) = (whole.clone(), client.to_vec());
            for _ in 0..1 + random.next() % 3 {
                if random.next().is_multiple_of(4) && !client.is_empty() {
                    let i = random.next() % client.len();
                    client[i] = [0, 1, u32::MAX, random.next() as u32][random.next() % 4];
                } else {
                    let head = if random.next().is_multiple_of(2) { 24 } else { data.len() };
                    let i = random.next() % head.min(data.len());
                    data[i] = random.next() as u8;
                }
            }
            if let Ok(out) = run(id, &client, &data, len) {
                assert!(out.len() <= 1 << 16, "{name}");
            }
        }
    }
}

#[test]
fn unshuffles_every_width() {
    for size in [1, 2, 3, 4, 5, 8, 12, 16, 40] {
        for len in [0, 1, 39, 40, 41, 640, 9001, 40_000] {
            let data: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
            let count = len / size;
            let mut shuffled = data.clone();
            for i in 0..count {
                for b in 0..size {
                    shuffled[b * count + i] = data[i * size + b];
                }
            }
            assert_eq!(run(SHUFFLE, &[size as u32], &shuffled, len), Ok(data), "{size} {len}");
        }
    }
}

#[test]
fn unpacks_n_bit_types() {
    // 12 bits from bit 4 on of a 4-byte number: 0x000, 0x003, 0x006, 0x009.
    let packed = unhex("000003006009");
    let little = unhex("00000000300000006000000090000000");
    let big = unhex("00000000000000300000006000000090");
    assert_eq!(run(NBIT, &[8, 0, 4, 1, 4, 0, 12, 4], &packed, 16), Ok(little));
    assert_eq!(run(NBIT, &[8, 0, 4, 1, 4, 1, 12, 4], &packed, 16), Ok(big));
    // A compound of such a number, a byte kept whole and an array of two 4-bit numbers.
    let client = [24, 0, 2, 3, 8, 3, 0, 1, 4, 0, 12, 4, 4, 4, 1, 5, 2, 2, 1, 1, 0, 4, 0];
    let packed = unhex("123ab45678cd9e");
    let expected = unhex("30120000ab040500 80670000cd090e00".replace(' ', "").as_str());
    assert_eq!(run(NBIT, &client, &packed, 16), Ok(expected));
    // A type nested without end, and one with more parts than there is room for.
    let deep: Vec<u32> = [0, 0, 1].into_iter().chain([2, 8].repeat(1000)).collect();
    assert!(run(NBIT, &deep, &packed, 16).is_err());
}

#[test]
fn a_damaged_checksum_is_an_error() {
    let data = sample(Kind::I16);
    let sum = fletcher32(&data);
    for (stored, good) in [
        (sum.to_le_bytes(), true),
        // As HDF5 before 1.6.3 wrote it.
        ([sum as u8, (sum >> 8) as u8, (sum >> 16) as u8, (sum >> 24) as u8], true),
        ([(sum >> 8) as u8, sum as u8, (sum >> 24) as u8, (sum >> 16) as u8], true),
        ((sum ^ 1).to_le_bytes(), false),
    ] {
        let chunk = [data.as_slice(), &stored].concat();
        assert_eq!(run(FLETCHER32, &[], &chunk, data.len()).is_ok(), good);
    }
    assert!(run(FLETCHER32, &[], &[1, 2, 3], 0).is_err());
}

#[test]
fn a_pipeline_runs_backwards_and_skips_masked_filters() {
    let data = sample(Kind::I32);
    let filter = |id, client: &[u32]| Filter { id, client: client.to_vec(), ..Filter::default() };
    let filters = [filter(SHUFFLE, &[4]), filter(DEFLATE, &[6]), filter(FLETCHER32, &[])];
    let count = data.len() / 4;
    let shuffled: Vec<u8> = (0..data.len()).map(|i| data[i % count * 4 + i / count]).collect();
    let checked = |mut chunk: Vec<u8>| {
        let sum = fletcher32(&chunk);
        chunk.extend(sum.to_le_bytes());
        chunk
    };
    let all = checked(fdeflate::compress_to_vec(&shuffled));
    let run = |mask, chunk: &[u8]| decode(&filters, mask, Cow::Borrowed(chunk), data.len(), 1 << 16).map(Cow::into_owned);
    assert_eq!(run(0, &all), Ok(data.clone()));
    assert_eq!(run(0b010, &checked(shuffled.clone())), Ok(data.clone()));
    assert_eq!(run(0b111, &data), Ok(data.clone()));
    assert!(matches!(run(0b111, &data[1..]), Err(Error::Format(_))));
}

#[test]
fn unpacking_stops_at_the_limit() {
    let bomb = fdeflate::compress_to_vec(&vec![0; 1 << 20]);
    let run = |hint, limit| apply(DEFLATE, &[], Cow::Borrowed(&bomb), hint, limit);
    assert!(matches!(run(10, 1000), Err(Error::TooLarge(_))));
    assert_eq!(run(10, 1 << 20).map(|d| d.len()), Ok(1 << 20));
    // A size only the chunk itself claims.
    let huge = [&u64::MAX.to_be_bytes()[..], &[0, 0, 16, 0]].concat();
    assert!(matches!(super::tests::run(LZ4, &[], &huge, 10), Err(Error::TooLarge(_))));
}

#[test]
fn an_unknown_filter_is_named() {
    let message = |id| run(id, &[], &[], 0).unwrap_err().to_string();
    assert!(message(32013).contains("ZFP") && message(32013).contains("32013"));
    assert!(message(4711).contains("4711"));
}
