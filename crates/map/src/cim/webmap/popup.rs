//! A web map's pop-up (`popupInfo`: a description or list of fields and its media, or the
//! `popupElements` of newer maps) as the CIM's, for one reader to take or report.

use serde_json::{Value, json};

use super::super::strs;
use super::{Notes, flag, list, num, object, word};
use crate::popup::{MAX_PARTS, MAX_ROWS};
use rustgis_data::loss::LossCode;

const LOST: LossCode = LossCode::DroppedArcgisPopup;

/// A layer's pop-up as `CIMPopupInfo`; `None` for a layer that shows none.
pub(super) fn read(l: &Value, notes: &mut Notes) -> Option<Value> {
    if flag(l, "disablePopup") == Some(true) {
        return None;
    }
    let p = object(l, "popupInfo")?;
    let known = [
        "title",
        "description",
        "fieldInfos",
        "mediaInfos",
        "expressionInfos",
        "popupElements",
        "showAttachments",
        // How a raster's values and empty ones show, and the order of records that are noted.
        "layerOptions",
        "relatedRecordsInfo",
    ];
    notes.rest(p, &known, "its pop-up's ", LOST);
    let mut out = Parts::default();
    out.describe(list(p, "fieldInfos"));
    let elements = list(p, "popupElements");
    if elements.is_empty() {
        match word(p, "description") {
            Some(text) => out.media.push(json!({"type": "CIMTextMediaInfo", "text": text})),
            None => out.table(p, list(p, "fieldInfos")),
        }
        list(p, "mediaInfos").iter().for_each(|m| out.medium(m));
        if flag(p, "showAttachments") == Some(true) {
            out.media.push(json!({"type": "CIMAttachmentsMediaInfo"}));
        }
    }
    for e in elements.iter().take(MAX_PARTS + 1) {
        match strs(e, "type").unwrap_or_default() {
            // Without a text of its own it is the description.
            "text" => {
                if let Some(text) = word(e, "text").or_else(|| word(p, "description")) {
                    out.media.push(json!({"type": "CIMTextMediaInfo", "text": text}));
                }
            }
            "fields" => {
                let own = list(e, "fieldInfos");
                out.describe(own);
                out.table(e, if own.is_empty() { list(p, "fieldInfos") } else { own });
            }
            "media" => {
                let own = list(e, "mediaInfos");
                let own = if own.is_empty() { list(p, "mediaInfos") } else { own };
                own.iter().for_each(|m| out.medium(m));
            }
            "expression" => {
                if let Some(x) = object(e, "expressionInfo") {
                    out.media.push(json!({"type": "CIMExpressionMediaInfo", "expression": script(x)}));
                }
            }
            "attachments" => out.media.push(json!({"type": "CIMAttachmentsMediaInfo"})),
            "relationship" => out.media.push(json!({"type": "CIMRelationshipMediaInfo"})),
            "utilityNetworkAssociations" => out.media.push(json!({"type": "CIMUtilityNetworkAssociationsMediaInfo"})),
            _ => out.media.push(json!({"type": "CIMMediaInfo"})),
        }
    }
    if out.dates {
        notes.approximated(LOST, "the way its pop-up writes dates, written as RustGIS writes them");
    }
    // One below another, in their order.
    for (i, m) in out.media.iter_mut().enumerate() {
        if let Some(m) = m.as_object_mut() {
            m.insert("row".into(), json!(i));
        }
    }
    let scripts: Vec<Value> = list(p, "expressionInfos").iter().map(script).collect();
    Some(json!({"type": "CIMPopupInfo", "title": strs(p, "title"), "expressionInfos": scripts,
        "fieldDescriptions": out.fields, "mediaInfos": out.media}))
}

fn script(x: &Value) -> Value {
    json!({"type": "CIMExpressionInfo", "name": strs(x, "name"), "title": strs(x, "title"), "expression": strs(x, "expression")})
}

#[derive(Default)]
struct Parts {
    fields: Vec<Value>,
    media: Vec<Value>,
    /// A field's dates are written in a way of their own.
    dates: bool,
}

impl Parts {
    /// What fields are called and how their numbers are written.
    fn describe(&mut self, infos: &[Value]) {
        for f in infos.iter().take(MAX_ROWS) {
            let Some(name) = word(f, "fieldName") else { continue };
            let format = object(f, "format");
            let shown = flag(f, "visible") != Some(false);
            self.dates |= shown && format.and_then(|f| word(f, "dateFormat")).is_some_and(|d| !d.starts_with("shortDate"));
            if self.fields.len() >= MAX_ROWS || self.fields.iter().any(|d| strs(d, "fieldName") == Some(name)) {
                continue;
            }
            let mut d = json!({"type": "CIMPopupFieldDescription", "fieldName": name, "alias": word(f, "label")});
            let places = format.and_then(|f| num(f, "places"));
            let separator = format.and_then(|f| flag(f, "digitSeparator"));
            if let Some(d) = d.as_object_mut()
                && (places.is_some() || separator == Some(true))
            {
                d.insert(
                    "numberFormat".into(),
                    json!({"type": "CIMNumericFormat", "roundingOption": "esriRoundNumberOfDecimals", "zeroPad": places.is_some(),
                        "roundingValue": places.unwrap_or(15.0), "useSeparator": separator == Some(true)}),
                );
            }
            self.fields.push(d);
        }
    }

    /// The fields of `infos` that show; none is no table.
    fn table(&mut self, of: &Value, infos: &[Value]) {
        let shown = infos.iter().filter(|f| flag(f, "visible") != Some(false));
        let names: Vec<&str> = shown.filter_map(|f| word(f, "fieldName")).take(MAX_ROWS + 1).collect();
        if !names.is_empty() {
            // (The pop-up's own title and description are no heading of its table.)
            let own = strs(of, "type") == Some("fields");
            let of = |key: &str| own.then(|| strs(of, key)).flatten();
            self.media.push(json!({"type": "CIMTableMediaInfo", "title": of("title"), "caption": of("description"), "fields": names}));
        }
    }

    fn medium(&mut self, m: &Value) {
        let value = object(m, "value").unwrap_or(&Value::Null);
        let kind = match strs(m, "type").unwrap_or_default() {
            "image" => "CIMImageMediaInfo",
            "barchart" => "CIMBarChartMediaInfo",
            "columnchart" => "CIMColumnChartMediaInfo",
            "linechart" => "CIMLineChartMediaInfo",
            "piechart" => "CIMPieChartMediaInfo",
            _ => "CIMMediaInfo",
        };
        self.media.push(json!({"type": kind, "title": strs(m, "title"), "caption": strs(m, "caption"),
            "sourceURL": strs(value, "sourceURL"), "linkURL": strs(value, "linkURL"), "refreshRate": num(m, "refreshInterval")}));
    }
}
