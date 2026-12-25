//! A layer's pop-up: `CIMPopupInfo` with its media, else what ArcGIS shows of its own: the display
//! field as the title over the fields that aren't hidden.

use serde_json::Value;

use super::structure::{list, num, on};
use super::{Ctx, kind, strs};
use crate::popup::{FieldRow, MAX_PARTS, MAX_ROWS, MAX_SCRIPTS, MAX_TEXT, Part, Popup, Run, Script, html, names, script_name};
use rustgis_data::arcade;
use rustgis_data::loss::LossCode;

const LOST: LossCode = LossCode::DroppedArcgisPopup;

/// The pop-up of the layer or table `v`, whose fields are those of `table`; `None` when it is what
/// RustGIS shows of any layer.
pub(super) fn read(v: &Value, table: &Value, ctx: &mut Ctx) -> Option<Popup> {
    let mut fields = Vec::new();
    let mut plain = true;
    for f in list(table, "fieldDescriptions").iter().take(MAX_ROWS) {
        let Some(name) = strs(f, "fieldName").filter(|n| !is_shape(n)) else { continue };
        if !on(f, "visible") {
            plain = false;
            continue;
        }
        let format = f.get("numberFormat").and_then(pattern).unwrap_or_default();
        plain &= f.get("numberFormat").is_none_or(super::structure::default_format);
        fields.push(FieldRow { field: name.to_string(), label: String::new(), format });
    }
    // As RustGIS lists them anyway: no list of its own.
    if plain {
        fields.clear();
    }
    let info = v.get("popupInfo").filter(|p| p.is_object());
    web_page(v, info.is_some(), ctx);
    let mut out = match info {
        Some(p) => from_info(p, &fields, ctx),
        None => {
            let mut out = Popup::default();
            if let Some(e) = table.get("displayExpressionInfo").filter(|e| e.is_object()) {
                ctx.seen(e);
                if let Some(s) = script(e, "display", ctx) {
                    out.title = format!("{{expression/{}}}", s.name);
                    out.scripts.push(s);
                }
            } else if let Some(name) = strs(table, "displayField").filter(|n| !n.is_empty() && !is_shape(n)) {
                out.title = format!("{{{name}}}");
            }
            if !out.title.is_empty() || !fields.is_empty() {
                out.parts.push(Part::Fields { title: String::new(), rows: fields });
            }
            out
        }
    };
    out.off = v.get("showPopups") == Some(&Value::Bool(false));
    (out != Popup::default()).then_some(out)
}

pub(super) fn is_shape(field: &str) -> bool {
    field.eq_ignore_ascii_case("shape")
}

/// The pop-up as a web page, which ArcMap had before; one of its two columns is what is shown
/// anyway, and none of it shows where there is a pop-up.
fn web_page(v: &Value, replaced: bool, ctx: &mut Ctx) {
    let Some(page) = v.get("htmlPopupFormat").filter(|p| p.is_object()) else { return };
    ctx.pass(page);
    let style = strs(page, "htmlPresentationStyle").unwrap_or("TwoColumnTable");
    if replaced || v.get("htmlPopupEnabled") == Some(&Value::Bool(false)) || style == "TwoColumnTable" {
        return;
    }
    ctx.dropped(
        LOST,
        match style {
            "RedirectedHTML" => "its pop-up being a web page: it lists the fields",
            "XSLStyleSheet" => "the look an XSL style sheet gives its pop-up: it lists the fields",
            _ => "a look of its pop-up this RustGIS doesn't know: it lists the fields",
        },
    );
}

fn from_info(p: &Value, fields: &[FieldRow], ctx: &mut Ctx) -> Popup {
    ctx.seen(p);
    let mut out = Popup { title: plain(strs(p, "title").unwrap_or_default(), ctx), ..Popup::default() };
    let infos = list(p, "expressionInfos");
    for (i, e) in infos.iter().enumerate() {
        ctx.seen(e);
        if i >= MAX_SCRIPTS {
            ctx.dropped(LOST, format!("the expressions of its pop-up past the first {MAX_SCRIPTS}"));
        } else {
            out.scripts.extend(script(e, "", ctx));
        }
    }
    let described = list(p, "fieldDescriptions");
    described.iter().for_each(|d| ctx.pass(d));
    let row = |name: &str| {
        let own = described.iter().find(|d| strs(d, "fieldName").is_some_and(|f| f.eq_ignore_ascii_case(name)));
        let label = own.and_then(|d| strs(d, "alias")).filter(|a| *a != name && !a.trim().is_empty()).unwrap_or_default();
        let format = own.and_then(|d| d.get("numberFormat"));
        let layers = || fields.iter().find(|f| f.field.eq_ignore_ascii_case(name)).map(|f| f.format.clone());
        FieldRow {
            field: name.to_string(),
            label: label.chars().take(1000).collect(),
            format: format.map_or_else(|| layers().unwrap_or_default(), |f| pattern(f).unwrap_or_default()),
        }
    };
    if described.iter().filter_map(|d| d.get("numberFormat")).any(|n| pattern(n).is_none()) {
        ctx.dropped(LOST, "a way of writing numbers in its pop-up");
    }
    // In rows and columns there, one below another here.
    let mut media: Vec<&Value> = list(p, "mediaInfos").iter().collect();
    let at = |m: &Value| (num(m, "row").unwrap_or(0.0) as i64, num(m, "column").unwrap_or(0.0) as i64);
    media.sort_by_key(|m| at(m));
    let mut look = media.iter().any(|m| at(m).1 > 0);
    if let Some(grid) = p.get("gridLayout") {
        ctx.pass(grid);
        look |= num(grid, "borderWidth").is_some_and(|w| w > 0.0);
    }
    for m in media {
        ctx.seen(m);
        if num(m, "refreshRate").is_some_and(|r| r > 0.0) {
            ctx.dropped(LOST, "a part of its pop-up reading its data again by itself");
        }
        if out.parts.len() >= MAX_PARTS {
            ctx.pass(m);
            ctx.dropped(LOST, format!("the parts of its pop-up past the first {MAX_PARTS}"));
            continue;
        }
        let heading = |key: &str, look: &mut bool, ctx: &mut Ctx| {
            let (parts, styled) = html(strs(m, key).unwrap_or_default());
            *look |= styled;
            let text: String = parts.iter().map(|p| if let Part::Text(runs) = p { said(runs) } else { String::new() }).collect();
            check(&text, ctx);
            text
        };
        match kind(m) {
            "CIMTextMediaInfo" => {
                let text = strs(m, "text").unwrap_or_default();
                if text.len() > MAX_TEXT {
                    ctx.dropped(LOST, "a text of its pop-up too long to show");
                    continue;
                }
                let (parts, styled) = html(text);
                look |= styled;
                for p in &parts {
                    match p {
                        Part::Text(runs) => runs.iter().for_each(|r| {
                            check(&r.text, ctx);
                            check(&r.link, ctx);
                        }),
                        Part::Image { url, .. } => check(url, ctx),
                        Part::Fields { .. } | Part::Arcade { .. } => {}
                    }
                }
                out.parts.extend(parts);
            }
            "CIMTableMediaInfo" => {
                let title = heading("title", &mut look, ctx);
                let caption = heading("caption", &mut look, ctx);
                if !caption.is_empty() {
                    out.parts.push(Part::Text(vec![Run { text: caption, ..Run::default() }]));
                }
                let named = list(m, "fields");
                if on(m, "useLayerFields") || named.is_empty() {
                    out.parts.push(Part::Fields { title, rows: fields.to_vec() });
                    continue;
                }
                if named.len() > MAX_ROWS {
                    ctx.dropped(LOST, format!("the fields of its pop-up past the first {MAX_ROWS}"));
                }
                let mut rows = Vec::new();
                for name in named.iter().take(MAX_ROWS).filter_map(Value::as_str) {
                    if name.contains('/') && script_name(name).is_none() {
                        ctx.dropped(LOST, "fields of related records in its pop-up");
                    } else if !is_shape(name) {
                        rows.push(row(name));
                    }
                }
                if !rows.is_empty() {
                    out.parts.push(Part::Fields { title, rows });
                }
            }
            "CIMImageMediaInfo" => {
                let title = heading("title", &mut look, ctx);
                let caption = heading("caption", &mut look, ctx);
                let (url, link) = (strs(m, "sourceURL").unwrap_or_default(), strs(m, "linkURL").unwrap_or_default());
                check(url, ctx);
                check(link, ctx);
                out.parts.push(Part::Image { title, url: url.to_string(), link: link.to_string() });
                if !caption.is_empty() {
                    out.parts.push(Part::Text(vec![Run { text: caption, ..Run::default() }]));
                }
            }
            "CIMExpressionMediaInfo" => {
                if let Some(e) = m.get("expression") {
                    ctx.seen(e);
                    let read = script(e, "a part", ctx);
                    out.parts.extend(read.map(|s| Part::Arcade { title: s.title, script: s.arcade }));
                }
            }
            other => {
                ctx.pass(m);
                ctx.dropped(
                    LOST,
                    match other {
                        "CIMAttachmentsMediaInfo" => "the attachments its pop-up shows",
                        "CIMRelationshipMediaInfo" => "the related records its pop-up lists",
                        "CIMUtilityNetworkAssociationsMediaInfo" => "the network associations its pop-up lists",
                        "CIMCarouselMediaInfo" => "a carousel in its pop-up",
                        o if o.ends_with("ChartMediaInfo") => "a chart in its pop-up",
                        _ => "a part of its pop-up of a kind this RustGIS doesn't know",
                    },
                );
            }
        }
    }
    if look {
        ctx.lost(
            super::NoteKind::Approximated,
            LOST,
            "the look of its pop-up (columns, borders, fonts, colors and alignment): its parts are one below another",
        );
    }
    out
}

fn said(runs: &[Run]) -> String {
    runs.iter().map(|r| r.text.as_str()).collect()
}

/// A title, whose HTML isn't shown there.
fn plain(text: &str, ctx: &mut Ctx) -> String {
    let title = if text.contains('<') {
        html(text).0.iter().map(|p| if let Part::Text(runs) = p { said(runs) } else { String::new() }).collect()
    } else {
        text.to_string()
    };
    check(&title, ctx);
    title
}

/// Notes what a template names that a pop-up here doesn't have.
fn check(template: &str, ctx: &mut Ctx) {
    if names(template).iter().any(|n| n.contains('/') && script_name(n).is_none()) {
        ctx.dropped(LOST, "fields of related records in its pop-up");
    }
}

/// An expression with its name, `name` when it has none; what of its script RustGIS doesn't have is
/// noted, and it says so where it is shown.
fn script(e: &Value, name: &str, ctx: &mut Ctx) -> Option<Script> {
    let source = strs(e, "expression").filter(|s| !s.trim().is_empty())?;
    match arcade::read(source) {
        Ok(p) => {
            for lacks in p.unsupported() {
                ctx.dropped(LossCode::DroppedArcgisExpression, format!("an Arcade expression in its pop-up, which uses {lacks}"));
            }
        }
        Err(_) => ctx.dropped(LossCode::DroppedArcgisExpression, "an Arcade expression in its pop-up that isn't written correctly"),
    }
    Some(Script {
        name: strs(e, "name").filter(|n| !n.is_empty()).unwrap_or(name).to_string(),
        title: strs(e, "title").unwrap_or_default().to_string(),
        arcade: source.to_string(),
    })
}

/// A number format as a pattern of Arcade's `Text`; `None` for one no pattern gives.
pub(super) fn pattern(n: &Value) -> Option<String> {
    let decimals = num(n, "roundingValue").unwrap_or(0.0).clamp(0.0, 15.0) as usize;
    if strs(n, "roundingOption").is_some_and(|o| o != "esriRoundNumberOfDecimals") {
        return None;
    }
    let percent = match kind(n) {
        "CIMNumericFormat" => "",
        // A fraction written as one; a number that is a percentage already has no pattern.
        "CIMPercentageFormat" if on(n, "adjustPercentage") => "%",
        _ => return None,
    };
    let whole = if on(n, "useSeparator") { "#,##0" } else { "0" };
    let digit = if on(n, "zeroPad") { "0" } else { "#" };
    let point = if decimals > 0 { "." } else { "" };
    let pattern = format!("{whole}{point}{}{percent}", digit.repeat(decimals));
    Some(if on(n, "showPlusSign") { format!("+{pattern};-{pattern}") } else { pattern })
}
