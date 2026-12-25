//! Coded values and subtypes: what a table's codes stand for, which ArcGIS's labels write in place
//! of the code and Arcade's `DomainName` reads. A document doesn't hold them: a service describes
//! them with its fields, and for a file geodatabase they are looked up through [`super::Ctx::codes`].

use rustgis_data::arcade::{self, Codes, Domain};
use serde_json::Value;

use super::structure::{list, num, on};
use super::{Style, strs};
use crate::symbology::LabelClass;

/// The most codes a script is given: each is written into its expression.
const MAX_CODES: usize = 2000;

/// The coded values a service's layer describes: its fields' domains, and its subtypes' own.
pub(super) fn of_service(layer: &Value) -> Option<Codes> {
    let read = |field: &str, subtype: Option<i64>, d: &Value| -> Option<Domain> {
        let coded = strs(d, "type") == Some("codedValue");
        let ends = list(d, "range");
        let range = ends.first().and_then(Value::as_f64).zip(ends.get(1).and_then(Value::as_f64)).filter(|_| !coded);
        let codes: Vec<_> = list(d, "codedValues")
            .iter()
            .take(if coded { MAX_CODES } else { 0 })
            .filter_map(|c| Some((rustgis_data::Value::from_json(c.get("code")?), strs(c, "name")?.to_string())))
            .collect();
        (coded || range.is_some()).then(|| Domain {
            field: field.to_string(),
            subtype,
            name: strs(d, "name").unwrap_or_default().to_string(),
            codes,
            range,
        })
    };
    let mut out = Codes::default();
    for f in list(layer, "fields") {
        out.domains.extend(strs(f, "name").zip(f.get("domain")).and_then(|(name, d)| read(name, None, d)));
    }
    let by = strs(layer, "typeIdField").or_else(|| strs(layer, "subtypeField")).filter(|f| !f.is_empty());
    if let Some(by) = by {
        out.subtype_field = Some(by.to_string());
        for t in list(layer, "types").iter().chain(list(layer, "subtypes")).take(MAX_CODES) {
            let Some(code) = num(t, "id").or_else(|| num(t, "code")).filter(|n| n.fract() == 0.0) else { continue };
            let code = code as i64;
            out.subtypes.push((code, strs(t, "name").unwrap_or_default().to_string()));
            for (field, d) in t.get("domains").and_then(Value::as_object).into_iter().flatten() {
                out.domains.extend(read(field, Some(code), d));
            }
        }
    }
    (!out.domains.is_empty() || !out.subtypes.is_empty()).then_some(out)
}

/// Gives `style`'s scripts the coded values they read, and writes labels of a coded field by what
/// its codes stand for, where `classes` (the layer's label classes, in the order read) say so.
/// Returns whether a script reads codes that there are none of.
pub(super) fn give(style: &mut Style, codes: Option<&Codes>, classes: &[&Value]) -> bool {
    let mut without = false;
    let mut script = |expr: &mut String| {
        let (new, lacking) = with_codes(expr, codes);
        without |= lacking;
        if let Some(new) = new {
            *expr = new;
        }
    };
    if let Some(l) = &mut style.labels {
        // The classes come in the document's order; one alone is the default one.
        let one = l.classes.is_empty();
        for (i, c) in std::iter::once(&mut l.default).filter(|_| one).chain(l.classes.iter_mut()).enumerate() {
            if classes.get(i).is_none_or(|v| on(v, "useCodedValue")) {
                describe(c, codes);
            }
            if let Some(e) = &mut c.by.text {
                script(e);
            }
        }
    }
    if let Some(r) = &mut style.renderer
        && let Ok(mut v) = serde_json::to_value(&*r)
    {
        let was = v.clone();
        texts(&mut v, 0, &mut script);
        if v != was
            && let Ok(new) = serde_json::from_value(v)
        {
            *r = new;
        }
    }
    without
}

/// Every text of `v` that is a script.
fn texts(v: &mut Value, depth: usize, change: &mut impl FnMut(&mut String)) {
    match v {
        _ if depth > 40 => {}
        Value::String(t) if t.starts_with("arcade") => change(t),
        Value::Array(a) => a.iter_mut().for_each(|v| texts(v, depth + 1, change)),
        Value::Object(o) => o.values_mut().for_each(|v| texts(v, depth + 1, change)),
        _ => {}
    }
}

/// `expr` with each script in it that reads codes given them as its second argument (`None` when
/// none does), and whether one reads codes that there are none of.
fn with_codes(expr: &str, codes: Option<&Codes>) -> (Option<String>, bool) {
    let mut out = String::new();
    let (mut rest, mut found, mut lacking) = (expr, false, false);
    while let Some(at) = ["arcade('", "arcade_text('"].iter().filter_map(|c| rest.find(c).map(|i| i + c.len())).min() {
        let (before, after) = rest.split_at(at);
        out.push_str(before);
        // To the quote that ends the text: one in it is doubled.
        let mut end = 0;
        while let Some(i) = after.get(end..).and_then(|t| t.find('\'')) {
            end += i;
            if after.get(end + 1..).is_some_and(|t| t.starts_with('\'')) {
                end += 2;
            } else {
                break;
            }
        }
        let (Some(inner), Some(next)) = (after.get(..end), after.get(end + 1..)) else {
            rest = after;
            break;
        };
        out.push_str(inner);
        out.push('\'');
        rest = next;
        let source = inner.replace("''", "'");
        let Some(program) = arcade::read(&source).ok().filter(|p| p.uses_codes() && next.starts_with(')')) else { continue };
        let Some(codes) = codes else {
            lacking = true;
            continue;
        };
        // Of a table's many, those of the fields the script names; all where it can't be told.
        let named: Vec<&str> = program.fields().chain(program.asked_fields()).collect();
        let lower = source.to_lowercase();
        let all = program.reads_all_fields() || !codes.domains.iter().any(|d| lower.contains(&d.field.to_lowercase()));
        let reads = |f: &str| all || named.iter().any(|n| n.eq_ignore_ascii_case(f)) || lower.contains(&f.to_lowercase());
        let kept = Codes { domains: codes.domains.iter().filter(|d| reads(&d.field)).cloned().collect(), ..codes.clone() };
        out.push_str(&format!(", {}", quoted(&kept.to_json())));
        found = true;
    }
    out.push_str(rest);
    if out.chars().count() > rustgis_data::query::MAX_LEN {
        return (None, true);
    }
    (found.then_some(out), lacking)
}

/// A text as the expression language writes it.
fn quoted(t: &str) -> String {
    format!("'{}'", t.replace('\'', "''"))
}

/// Labels a coded field by its codes' descriptions, a code that has none by itself.
fn describe(c: &mut LabelClass, codes: Option<&Codes>) {
    if c.by.text.as_deref().is_some_and(|e| !e.trim().is_empty()) {
        return;
    }
    let Some(codes) = codes else { return };
    let domains: Vec<Domain> =
        codes.domains.iter().filter(|d| d.field.eq_ignore_ascii_case(&c.field) && !d.codes.is_empty()).cloned().collect();
    let by_subtype = codes.subtype_field.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(&c.field));
    if domains.is_empty() && !by_subtype {
        return;
    }
    let name = Value::String(c.field.clone()).to_string();
    let find = if by_subtype { "SubtypeName($feature)".to_string() } else { format!("DomainName($feature, {name})") };
    let source = format!("var d = {find}; return IIf(IsEmpty(d), $feature[{name}], d)");
    let own = Codes { domains, ..codes.clone() };
    let expr = format!("arcade({}, {})", quoted(&source), quoted(&own.to_json()));
    if expr.chars().count() <= rustgis_data::query::MAX_LEN {
        c.by.text = Some(expr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustgis_data::{Dataset, Field, FieldType, GeometryType};
    use serde_json::json;

    fn codes() -> Codes {
        of_service(&json!({"fields": [
            {"name": "KIND", "domain": {"type": "codedValue", "name": "K", "codedValues": [{"name": "Farmer's road", "code": 1}, {"name": "Path", "code": 2}]}},
            {"name": "N", "domain": {"type": "range", "range": [0, 5]}}, {"name": "S", "domain": null}],
            "typeIdField": "S", "types": [{"id": 7, "name": "Town", "domains": {}}]}))
        .unwrap()
    }

    fn class(name: &str, field: &str) -> LabelClass {
        let l = crate::Labeling::default_for(&Dataset::new("", GeometryType::Point, Vec::new()));
        LabelClass { name: name.into(), field: field.into(), ..l.default }
    }

    fn value(expr: &str, row: Vec<rustgis_data::Value>) -> String {
        let mut ds =
            Dataset::new("t", GeometryType::None, vec![Field::new("KIND", FieldType::Integer), Field::new("S", FieldType::Integer)]);
        ds.push(None, row);
        let e = rustgis_data::query::parse(expr, &ds).unwrap_or_else(|e| panic!("{e}: {expr}"));
        rustgis_data::query::value(&e, &ds, 0, &rustgis_data::query::Env::default()).to_string()
    }

    #[test]
    fn coded_values_are_written_by_what_they_stand_for() {
        let int = rustgis_data::Value::Int;
        let script = "upper(arcade('DomainName($feature, ''KIND'')'))";
        let mut c = class("", "kind");
        describe(&mut c, Some(&codes()));
        let e = c.by.text.clone().unwrap();
        assert_eq!(value(&e, vec![int(1), int(7)]), "Farmer's road");
        // A code its domain hasn't is itself.
        assert_eq!(value(&e, vec![int(9), int(7)]), "9");
        let mut c = class("", "S");
        describe(&mut c, Some(&codes()));
        assert_eq!(value(&c.by.text.unwrap(), vec![int(1), int(7)]), "Town");
        // A field without codes stays a field.
        let mut c = class("", "N");
        describe(&mut c, Some(&codes()));
        assert_eq!(c.by.text, None);
        let with = with_codes(script, Some(&codes())).0.unwrap();
        assert_eq!(value(&with, vec![int(2), int(7)]), "PATH");
        assert_eq!(with_codes(script, None), (None, true));
        assert_eq!(with_codes("arcade('Round($feature.N, 1)')", Some(&codes())), (None, false));
        assert_eq!(with_codes("\"KIND\" + 1", Some(&codes())), (None, false));
    }

    #[test]
    fn a_label_class_can_ask_for_the_code_itself() {
        let mut style =
            Style { labels: Some(crate::Labeling::default_for(&Dataset::new("", GeometryType::Point, Vec::new()))), ..Style::default() };
        let l = style.labels.as_mut().unwrap();
        l.classes = ["a", "b"].map(|n| class(n, "KIND")).to_vec();
        let classes = [json!({"name": "a", "useCodedValue": false}), json!({"name": "b", "useCodedValue": true})];
        assert!(!give(&mut style, Some(&codes()), &classes.iter().collect::<Vec<_>>()));
        let l = style.labels.unwrap();
        assert_eq!(l.classes.iter().map(|c| c.by.text.is_some()).collect::<Vec<_>>(), [false, true]);
    }
}
