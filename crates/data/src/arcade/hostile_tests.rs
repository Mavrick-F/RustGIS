//! Damaged scripts: run or refused, never a panic. What the `arcade` fuzz target looks for, in
//! small and the same on every run.

use super::*;
use crate::{Coord, Dataset, Field, FieldType, Geometry, GeometryType, query};

const SEEDS: &[&str] = include!("seeds.rs");
const BITS: [&str; 24] = [
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    ",",
    ";",
    "'",
    "\"",
    "`",
    "${",
    "$feature",
    ".n",
    "1e308",
    "-1",
    "null",
    "return ",
    "for (;;) ",
    "é",
    "function f(a) { return f(a) }",
    "f(1)",
    "/",
    "[1,2,3]",
];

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
    std::env::var("RUSTGIS_MUTATIONS").ok().and_then(|n| n.parse().ok()).unwrap_or(300)
}

fn check(text: &str, ds: &Dataset) {
    if read(text).is_err() {
        return;
    }
    assert_eq!(rename_fields(text, |_| None).as_deref(), Ok(text));
    let new = rename_fields(text, |f| Some(format!("{f}.\"x"))).unwrap();
    assert!(read(&new).is_ok(), "{new:?} doesn't read, renamed from {text:?}");
    let _ = query::select(&format!("{} = 1", to_expression(text)), ds);
    if let Some(sql) = to_sql(text) {
        let _ = query::select(&format!("{sql} = 1"), ds);
    }
}

#[test]
fn damaged_scripts_never_panic() {
    let mut ds = Dataset::new(
        "t",
        GeometryType::Point,
        vec![Field::new("name", FieldType::Text), Field::new("n", FieldType::Double), Field::new("d", FieldType::Date)],
    );
    let d = crate::Value::parse("2026-03-05", FieldType::Date);
    ds.push(Some(Geometry::Point(Coord::new(1.0, 2.0))), vec![crate::Value::Text("a, b".into()), crate::Value::Float(-1.5), d]);
    ds.push(None, vec![crate::Value::Null, crate::Value::Null, crate::Value::Null]);
    let mut r = Random(0x9E37_79B9_7F4A_7C15);
    for seed in SEEDS {
        check(seed, &ds);
        for _ in 0..rounds() {
            let mut t: Vec<char> = seed.chars().collect();
            for _ in 0..=r.below(3) {
                let at = r.below(t.len());
                match r.below(4) {
                    0 => drop(t.remove(at)),
                    1 => t.truncate(at.max(1)),
                    2 => {
                        // A piece of a script, moved.
                        let to = (at + r.below(12)).min(t.len());
                        let piece: Vec<char> = t.drain(at..to).collect();
                        let into = r.below(t.len() + 1);
                        t.splice(into..into, piece);
                    }
                    _ => drop(t.splice(at..at, BITS[r.below(BITS.len())].chars())),
                }
                if t.is_empty() {
                    t.push('1');
                }
            }
            check(&t.into_iter().collect::<String>(), &ds);
        }
    }
}
