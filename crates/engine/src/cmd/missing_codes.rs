//! Numbers written for a missing value, such as -99997, said when their file is added (#5518).
//! A file doesn't say which numbers are codes, so none is changed: Set Values To Null does that.

use crate::notice_text::NoticeText;
use rustgis_data::{Dataset, ValueRef};
use std::collections::BTreeMap;

/// The fewest rows of a field that hold a number before it is taken for a code.
const MIN_ROWS: usize = 3;

/// The most characters of a field's name the notice gives.
const MAX_FIELD_NAME: usize = 40;

/// `value` when it is written as codes for a missing value are: -999, or four digits or more, all
/// nines but the last, which isn't 0 (-9999, -99997, -999999).
fn code(value: ValueRef<'_>) -> Option<i64> {
    let n = match value {
        ValueRef::Int(n) => n,
        // Whole, and within an integer's range (-2^63 up), so the cast is exact. Codes are negative.
        ValueRef::Float(f) if f.fract() == 0.0 && (-9_223_372_036_854_775_808.0..=-999.0).contains(&f) => f as i64,
        _ => return None,
    };
    if n > -999 {
        return None;
    }
    let (rest, last) = (n.unsigned_abs() / 10, n.unsigned_abs() % 10);
    let nines = rest.checked_add(1).and_then(|r| r.checked_ilog10().and_then(|digits| 10u64.checked_pow(digits)).map(|p| p == r));
    (nines == Some(true) && (last == 9 || (rest >= 999 && last != 0))).then_some(n)
}

/// What to say of the layer or table `name`: each code [`MIN_ROWS`] or more rows of a numeric
/// field hold, when every other number of the field that isn't itself written as a code is above
/// a tenth of it, so far from it. `None` when there are none.
///
/// It runs on the window thread, as the layer or table lands, without Cancel: the layers come from
/// many readers, and this is the one place they all pass. It is one pass over each numeric column,
/// which allocates nothing for a cell; 500,000 rows of 100 numeric fields, 50 million cells, took
/// about a third of a second in an optimized build. A layer read in place holds no rows to look at.
pub(super) fn note(name: &str, ds: &Dataset) -> Option<NoticeText> {
    let mut found = Vec::new();
    for (fi, field) in ds.fields.iter().enumerate().filter(|(_, f)| f.ty.is_numeric()) {
        // Few numbers are written as codes, so this stays small whatever the column holds.
        let mut codes: BTreeMap<i64, usize> = BTreeMap::new();
        let mut lowest = f64::INFINITY;
        for value in ds.features.column(fi) {
            if let Some(c) = code(value) {
                *codes.entry(c).or_default() += 1;
                continue;
            }
            match value {
                ValueRef::Int(n) => lowest = lowest.min(n as f64),
                ValueRef::Float(f) if f.is_finite() => lowest = lowest.min(f),
                _ => {}
            }
        }
        for (c, rows) in codes.into_iter().filter(|&(c, rows)| rows >= MIN_ROWS && lowest > c as f64 / 10.0) {
            let shown: String = field.name.chars().take(MAX_FIELD_NAME).map(|c| if c.is_control() { '?' } else { c }).collect();
            found.push(NoticeText::format(
                "{code} in '{field}' ({rows} rows)",
                [("code", c.to_string().into()), ("field", shown.into()), ("rows", rows.to_string().into())],
            ));
        }
    }
    (!found.is_empty()).then(|| {
        NoticeText::format(
            "{name}: {codes} may stand for missing values, which count in means, sums and class breaks. Set Values To Null turns them into null",
            [("name", name.to_string().into()), ("codes", NoticeText::list_capped(found))],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustgis_data::{Field, FieldType, GeometryType, Value};

    #[test]
    fn codes_are_nines_but_for_the_last_digit() {
        for n in [-999, -9999, -9991, -99_995, -99_997, -999_999, -99_999_999] {
            assert_eq!(code(ValueRef::Int(n)), Some(n), "{n}");
            assert_eq!(code(ValueRef::Float(n as f64)), Some(n), "{n}.0");
        }
        for n in [-99, -998, -9990, -9989, -10_000, -19_999, 999, 9999, 0, i64::MIN, i64::MAX] {
            assert_eq!(code(ValueRef::Int(n)), None, "{n}");
        }
        for f in [-9999.5, f64::NAN, f64::NEG_INFINITY, -1e300] {
            assert_eq!(code(ValueRef::Float(f)), None, "{f}");
        }
        assert_eq!(code(ValueRef::Text("-9999")), None);
        // Past 2^53 a double still holds some of them exactly.
        assert_eq!(code(ValueRef::Int(-9_999_999_999_999_998)), Some(-9_999_999_999_999_998));
        assert_eq!(code(ValueRef::Float(-9_999_999_999_999_998.0)), Some(-9_999_999_999_999_998));
    }

    #[test]
    fn a_code_past_2_53_is_said_in_a_whole_number_and_a_decimal_field() {
        let fields = vec![Field::new("n", FieldType::Integer), Field::new("x", FieldType::Double)];
        let mut ds = Dataset::new("big", GeometryType::None, fields);
        for _ in 0..3 {
            ds.push(None, vec![Value::Int(-9_999_999_999_999_998), Value::Float(-9_999_999_999_999_998.0)]);
        }
        let said = note("big", &ds).unwrap().english();
        assert!(said.contains("-9999999999999998 in 'n' (3 rows)"), "{said}");
        assert!(said.contains("-9999999999999998 in 'x' (3 rows)"), "{said}");
    }

    #[test]
    fn a_notice_names_five_and_counts_the_rest() {
        let fields = (0..7).map(|i| Field::new(format!("f\n{i}{}", "x".repeat(60)), FieldType::Integer)).collect();
        let mut ds = Dataset::new("wide", GeometryType::None, fields);
        for _ in 0..3 {
            ds.push(None, vec![Value::Int(-99_997); 7]);
        }
        let said = note("wide", &ds).unwrap().english();
        assert_eq!(said.matches("-99997 in 'f?").count(), 5, "{said}");
        assert!(said.contains("; 2 more may stand for missing values"), "{said}");
        assert!(!said.contains(&"x".repeat(40)) && !said.contains('\n'), "{said}");
    }
}
