//! Reading a CIM object's properties: leniently, as the files are hostile, and by either spelling
//! where the specification and the files Pro writes differ in case.

use serde_json::Value;

use crate::cim::Ctx;
use rustgis_data::loss::LossCode;

/// The property `k` of `v`, by its name or, failing that, in another case (`URL` for `url`,
/// `XScaleFactor` for `xScaleFactor`); a null is none.
pub(in crate::cim) fn get<'v>(v: &'v Value, k: &str) -> Option<&'v Value> {
    let o = v.as_object()?;
    let found = o.get(k).or_else(|| o.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v));
    found.filter(|v| !v.is_null())
}

/// A finite number, held within ±1e9.
pub(in crate::cim) fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite()).map(|n| n.clamp(-1e9, 1e9))
}

pub(in crate::cim) fn num(v: &Value, k: &str) -> Option<f64> {
    get(v, k).and_then(number)
}

/// A number, or `or` where it isn't given.
pub(in crate::cim) fn num_or(v: &Value, k: &str, or: f64) -> f64 {
    num(v, k).unwrap_or(or)
}

/// Whether a flag is set; one not given is not.
pub(in crate::cim) fn flag(v: &Value, k: &str) -> bool {
    get(v, k).and_then(Value::as_bool).unwrap_or(false)
}

pub(in crate::cim) fn text<'v>(v: &'v Value, k: &str) -> &'v str {
    get(v, k).and_then(Value::as_str).unwrap_or_default()
}

pub(in crate::cim) fn list<'v>(v: &'v Value, k: &str) -> &'v [Value] {
    get(v, k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

/// A list's numbers, those that are.
pub(in crate::cim) fn numbers(v: &Value, k: &str) -> Vec<f64> {
    list(v, k).iter().filter_map(number).collect()
}

/// An enumerated value by its name, one of `names` (the specification's, all of them): Pro writes
/// the name, older files its number, which they are in the order of. Empty where it isn't given;
/// one that is none of them reads so too, and is said with `code`.
pub(in crate::cim) fn word(v: &Value, k: &str, names: &[&'static str], code: LossCode, ctx: &mut Ctx) -> &'static str {
    let Some(given) = get(v, k) else { return "" };
    let found = match given {
        Value::String(s) if s.is_empty() => return "",
        Value::String(s) => names.iter().find(|n| n.eq_ignore_ascii_case(s)),
        n => n.as_u64().and_then(|n| names.get(usize::try_from(n).ok()?)),
    };
    found.copied().unwrap_or_else(|| {
        let shown: String = given.as_str().map_or_else(|| given.to_string(), str::to_string).chars().take(40).collect();
        ctx.approximated(code, format!("the unknown value {shown:?} of {k}, read as if not given"));
        ""
    })
}
