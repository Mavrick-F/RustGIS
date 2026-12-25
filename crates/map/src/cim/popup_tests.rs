use serde_json::{Value, json};

use super::popup::{pattern, read};
use super::{Ctx, Report};
use crate::popup::{Part, Popup};

fn popup(v: Value) -> (Option<Popup>, Vec<String>) {
    let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
    let mut ctx = Ctx::new("", &mut images, &mut report);
    let table = v.get("featureTable").cloned().unwrap_or_default();
    let out = read(&v, &table, &mut ctx);
    ctx.seen(&v);
    super::coverage::report_unread(&v, &mut ctx);
    (out, report.notes.iter().map(|n| n.text.clone()).collect())
}

#[test]
fn a_layers_own_pop_up_is_read_with_its_expressions() {
    let (p, notes) = popup(json!({"popupInfo": {
        "type": "CIMPopupInfo",
        "title": "Well {ID}",
        "expressionInfos": [{"type": "CIMExpressionInfo", "name": "deep", "title": "Depth", "expression": "$feature.D * 2"}],
        "fieldDescriptions": [{"type": "CIMPopupFieldDescription", "fieldName": "D", "alias": "Depth (m)",
            "numberFormat": {"type": "CIMNumericFormat", "roundingOption": "esriRoundNumberOfDecimals", "roundingValue": 2, "zeroPad": true}}],
        "mediaInfos": [
            {"type": "CIMTableMediaInfo", "row": 2, "fields": ["D", "expression/deep", "Shape"], "refreshRateUnit": "esriTimeUnitsSeconds"},
            {"type": "CIMTextMediaInfo", "row": 1, "text": "<p>About {ID}</p>"},
            {"type": "CIMImageMediaInfo", "row": 3, "sourceURL": "https://example.org/{ID}.png"},
            {"type": "CIMExpressionMediaInfo", "row": 4, "expression": {"type": "CIMExpressionInfo", "title": "More", "expression": "'x'"}}
        ]
    }}));
    let p = p.unwrap();
    assert_eq!(p.title, "Well {ID}");
    assert_eq!(p.scripts[0].name, "deep");
    let Part::Text(runs) = &p.parts[0] else { panic!("{p:?}") };
    assert_eq!(runs[0].text, "About {ID}");
    let Part::Fields { rows, .. } = &p.parts[1] else { panic!("{p:?}") };
    assert_eq!(
        rows.iter().map(|r| (r.field.as_str(), r.label.as_str(), r.format.as_str())).collect::<Vec<_>>(),
        [("D", "Depth (m)", "0.00"), ("expression/deep", "", "")]
    );
    assert!(matches!(p.parts[2], Part::Image { .. }) && matches!(p.parts[3], Part::Arcade { .. }));
    assert_eq!(notes, [""; 0]);
}

#[test]
fn what_a_pop_up_has_no_place_for_is_said() {
    let (_, notes) = popup(json!({"popupInfo": {
        "type": "CIMPopupInfo",
        "title": "{relationships/0/NAME}",
        "gridLayout": {"type": "CIMPopupLayout", "borderWidth": 2},
        "expressionInfos": [{"type": "CIMExpressionInfo", "name": "a", "expression": "GetUser().username"}, {"type": "CIMExpressionInfo", "name": "b", "expression": "1 +"}],
        "mediaInfos": [
            {"type": "CIMAttachmentsMediaInfo"},
            {"type": "CIMPieChartMediaInfo"},
            {"type": "CIMTextMediaInfo", "refreshRate": 5, "text": "<font color='red'>x</font>"},
            {"type": "CIMNewMediaInfo"}
        ]
    }}));
    let mut notes = notes;
    notes.sort();
    assert_eq!(
        notes,
        [
            "a chart in its pop-up",
            "a part of its pop-up of a kind this RustGIS doesn't know",
            "a part of its pop-up reading its data again by itself",
            "an Arcade expression in its pop-up that isn't written correctly",
            "an Arcade expression in its pop-up, which uses GetUser",
            "fields of related records in its pop-up",
            "the attachments its pop-up shows",
            "the look of its pop-up (columns, borders, fonts, colors and alignment): its parts are one below another",
        ]
    );
}

#[test]
fn without_one_the_display_field_heads_the_fields_that_show() {
    let field = |name: &str, visible: bool| json!({"fieldName": name, "visible": visible});
    let (p, notes) = popup(json!({"featureTable": {
        "displayField": "NAME",
        "fieldDescriptions": [field("Shape", false), field("NAME", true), field("CODE", false)]
    }}));
    let p = p.unwrap();
    assert_eq!(p.title, "{NAME}");
    let Part::Fields { rows, .. } = &p.parts[0] else { panic!("{p:?}") };
    assert_eq!(rows.iter().map(|r| r.field.as_str()).collect::<Vec<_>>(), ["NAME"]);
    assert_eq!(notes, [""; 0]);
    // Nothing hidden: every field, whatever the data holds.
    let (p, _) = popup(json!({"featureTable": {"displayField": "NAME", "fieldDescriptions": [field("NAME", true)]}}));
    assert_eq!(p.unwrap().parts, [Part::Fields { title: String::new(), rows: vec![] }]);
    assert_eq!(popup(json!({"featureTable": {}})).0, None);
    assert!(popup(json!({"showPopups": false})).0.unwrap().off);
}

#[test]
fn a_pop_up_page_of_two_columns_is_no_loss() {
    let page =
        |style: &str| json!({"htmlPopupEnabled": true, "htmlPopupFormat": {"type": "CIMHtmlPopupFormat", "htmlPresentationStyle": style}});
    assert_eq!(popup(page("TwoColumnTable")).1, [""; 0]);
    assert_eq!(popup(page("XSLStyleSheet")).1, ["the look an XSL style sheet gives its pop-up: it lists the fields"]);
    assert_eq!(popup(page("Hologram")).1, ["a look of its pop-up this RustGIS doesn't know: it lists the fields"]);
    let mut hidden = page("XSLStyleSheet");
    hidden["popupInfo"] = json!({"type": "CIMPopupInfo"});
    assert_eq!(popup(hidden).1, [""; 0]);
}

#[test]
fn number_formats_are_patterns() {
    let n = |more: Value| {
        let mut v = json!({"type": "CIMNumericFormat", "roundingOption": "esriRoundNumberOfDecimals", "roundingValue": 2});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        pattern(&v)
    };
    assert_eq!(n(json!({})).unwrap(), "0.##");
    assert_eq!(n(json!({"zeroPad": true, "useSeparator": true})).unwrap(), "#,##0.00");
    assert_eq!(n(json!({"roundingValue": 0, "showPlusSign": true})).unwrap(), "+0;-0");
    assert_eq!(n(json!({"type": "CIMPercentageFormat", "adjustPercentage": true, "roundingValue": 0})).unwrap(), "0%");
    assert_eq!(n(json!({"roundingOption": "esriRoundNumberOfSignificantDigits"})), None);
    assert_eq!(n(json!({"type": "CIMFractionFormat"})), None);
}
