//! Arcade scripts: read, their fields renamed, brought to the expression language where they can
//! be, and run over a few features.
//!
//! Run so far without coverage guidance only (see `README.md`).
#![no_main]

use libfuzzer_sys::fuzz_target;
use rustgis_data::{Coord, Dataset, Field, FieldType, Geometry, GeometryType, Value, arcade, query};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if arcade::read(text).is_err() {
        return;
    }
    let same = arcade::rename_fields(text, |_| None);
    assert_eq!(same.as_deref(), Ok(text), "nothing renamed changes nothing");
    if let Ok(new) = arcade::rename_fields(text, |f| Some(format!("{f}.\"x"))) {
        assert!(arcade::read(&new).is_ok(), "{new:?} doesn't read, renamed from {text:?}");
    }
    let mut ds = Dataset::new(
        "t",
        GeometryType::Point,
        vec![Field::new("name", FieldType::Text), Field::new("n", FieldType::Double), Field::new("d", FieldType::Date)],
    );
    let d = Value::parse("2026-03-05", FieldType::Date);
    ds.push(Some(Geometry::Point(Coord::new(1.0, 2.0))), vec![Value::Text("a, b".into()), Value::Float(-1.5), d]);
    ds.push(None, vec![Value::Null, Value::Null, Value::Null]);
    let _ = query::select(&format!("{} = 1", arcade::to_expression(text)), &ds);
    if let Some(sql) = arcade::to_sql(text) {
        let _ = query::select(&format!("{sql} = 1"), &ds);
    }
});
