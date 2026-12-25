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
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut todo = vec![doc];
    while let Some(v) = todo.pop() {
        if ctx.was_passed(v) {
            continue;
        }
        let name = kind(v);
        if !name.is_empty() && !ctx.was_seen(v) {
            *counts.entry(name.chars().take(80).collect()).or_default() += 1;
            continue;
        }
        match v {
            Value::Array(a) => todo.extend(a),
            Value::Object(o) => todo.extend(o.values()),
            _ => {}
        }
    }
    for (name, n) in counts {
        let code = types::fate(&name).map_or(LossCode::DroppedArcgisType, |f| f.code);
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
