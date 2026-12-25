//! The closing walk of a document: every object with a `type` that no reader marked
//! ([`Ctx::seen`]) is reported, counted by layer and type, with the code [`types::fate`] gives it.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{Ctx, kind, types};
use rustgis_data::loss::LossCode;

/// Reports what of `doc` wasn't read, about the layer in `ctx.layer`. An object left out is
/// counted once: what it holds goes with it. Walks with a list of its own, not by recursion, as
/// depth is the file's.
pub fn report_unread(doc: &Value, ctx: &mut Ctx) {
    let mut counts: BTreeMap<(String, &str), (LossCode, usize)> = BTreeMap::new();
    // Each with the code of the object that holds it: a helper of ArcGIS's own (a `PropertySet`, a
    // network analyst's solver) is a part of its owner.
    let mut todo = vec![(doc, LossCode::DroppedArcgisType)];
    while let Some((v, owner)) = todo.pop() {
        if ctx.was_passed(v) {
            continue;
        }
        let name = kind(v);
        if !name.is_empty() && !ctx.was_seen(v) {
            let code = types::fate(name).map_or(if name.starts_with("CIM") { LossCode::DroppedArcgisType } else { owner }, |f| f.code);
            counts.entry((name.chars().take(80).collect(), code.spec().id)).or_insert((code, 0)).1 += 1;
            continue;
        }
        let owner = types::fate(name).map_or(owner, |f| f.code);
        match v {
            Value::Array(a) => todo.extend(a.iter().map(|v| (v, owner))),
            Value::Object(o) => todo.extend(o.values().map(|v| (v, owner))),
            _ => {}
        }
    }
    for ((name, _), (code, n)) in counts {
        for _ in 0..n.min(10_000) {
            ctx.dropped(code, format!("{name}, not read"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qgis::Report;
    use serde_json::json;

    #[test]
    fn what_no_reader_marked_is_reported_once_per_type_with_its_code() {
        let doc =
            json!({"type": "CIMMap", "a": [{"type": "CIMChart"}, {"type": "CIMChart"}, {"type": "CIMMadeUp", "in": {"type": "CIMChart"}}]});
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("", &mut images, &mut report);
        ctx.seen(&doc);
        report_unread(&doc, &mut ctx);
        let said: Vec<_> = report.notes.iter().map(|n| (n.loss, n.text.as_str(), n.count)).collect();
        assert_eq!(
            said,
            [(Some(LossCode::DroppedArcgisChart), "CIMChart, not read", 2), (Some(LossCode::DroppedArcgisType), "CIMMadeUp, not read", 1)]
        );
    }

    #[test]
    fn a_document_read_whole_reports_nothing() {
        let doc = json!({"type": "CIMMap"});
        let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
        let mut ctx = Ctx::new("", &mut images, &mut report);
        ctx.seen(&doc);
        report_unread(&doc, &mut ctx);
        assert!(report.notes.is_empty());
    }
}
