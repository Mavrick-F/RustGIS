//! Damaged documents: read or refused, never a panic. What the `arcgis` fuzz target looks for, in
//! small and the same on every run.

use serde_json::{Value, json};

use super::*;

const SEEDS: &[&str] = include!("seeds.rs");

/// Numbers that look random and are the same on every run (xorshift).
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// How many damaged inputs each seed gives: more with `RUSTGIS_MUTATIONS`.
fn rounds() -> usize {
    std::env::var("RUSTGIS_MUTATIONS").ok().and_then(|n| n.parse().ok()).unwrap_or(400)
}

fn count(v: &Value) -> usize {
    1 + match v {
        Value::Array(a) => a.iter().map(count).sum(),
        Value::Object(o) => o.values().map(count).sum(),
        _ => 0,
    }
}

/// The `n`th value in `v`, itself first.
fn nth<'v>(v: &'v mut Value, n: &mut usize) -> Option<&'v mut Value> {
    if *n == 0 {
        return Some(v);
    }
    *n -= 1;
    match v {
        Value::Array(a) => a.iter_mut().find_map(|x| nth(x, n)),
        Value::Object(o) => o.values_mut().find_map(|x| nth(x, n)),
        _ => None,
    }
}

fn odd(r: &mut Random, whole: &Value) -> Value {
    let any = |r: &mut Random| {
        let (mut v, mut n) = (whole.clone(), r.below(count(whole)));
        nth(&mut v, &mut n).map(Value::take).unwrap_or_default()
    };
    match r.below(14) {
        0 => Value::Null,
        1 => json!(-1),
        2 => json!(1e308),
        3 => json!(-1e-308),
        4 => json!(i64::MIN),
        5 => json!(u64::MAX),
        6 => json!(""),
        7 => json!("é\u{0}'\"\\"),
        8 => json!([]),
        9 => json!({}),
        10 => json!("x".repeat(20_000)),
        11 => json!([[[[any(r)]]]]),
        12 => json!(vec![any(r); 40]),
        _ => any(r),
    }
}

fn read(bytes: &[u8]) {
    let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("", false));
    let mut report = Report::default();
    let _ = read_projects(bytes, "", &mut images, &mut report);
}

#[test]
fn damaged_documents_never_panic() {
    let mut r = Random(0x9E37_79B9_7F4A_7C15);
    for seed in SEEDS {
        read(seed.as_bytes());
        let whole: Value = serde_json::from_str(seed).unwrap();
        for _ in 0..rounds() {
            let mut v = whole.clone();
            for _ in 0..=r.below(4) {
                let mut n = r.below(count(&v));
                let new = odd(&mut r, &whole);
                if let Some(at) = nth(&mut v, &mut n) {
                    *at = new;
                }
            }
            read(v.to_string().as_bytes());
            // And its bytes, in no order JSON knows.
            let mut b = seed.as_bytes().to_vec();
            for _ in 0..=r.below(6) {
                let at = r.below(b.len());
                match r.below(3) {
                    0 => b[at] = r.below(256) as u8,
                    1 => b.truncate(at.max(1)),
                    _ => b.insert(at, b"{}[]\",:0-"[r.below(10)]),
                }
            }
            read(&b);
        }
    }
}
