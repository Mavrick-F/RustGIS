//! Legends, scale bars, north arrows and tables.

use serde_json::Value;

use super::{APPROXIMATED, DROPPED, FRAME, MM_PER_PT, Making, dress, frame_place, turn, turned};
use crate::Rgba;
use crate::cim::labels::text::{self, LAYOUT_TEXT, Says, TextLook, flag, list, num, object, word};
use crate::cim::{Ctx, PT, kind, symbol};
use crate::layout::{
    ElementKind, LEGEND_LEVEL_SIZE, LEGEND_PATCH_HEIGHT_RANGE, LEGEND_PATCH_WIDTH_RANGE, LEGEND_TEXT_PT, LayerNames, LegendFit,
    LegendLevel, LegendStyles, MAX_LEGEND_COLUMNS, MAX_SCALE_BEFORE_ZERO, MAX_SCALE_DECIMALS, MAX_SCALE_DIVISION_VALUE,
    MAX_SCALE_DIVISIONS, MAX_SCALE_SUBDIVISIONS, MAX_UNIT_LABEL_CHARS, MIN_SCALE_DIVISION_VALUE, ScaleBarFit, ScaleBarStyle,
    ScaleLabelPosition, ScaleUnits, TextHalo, UnitLabelPosition,
};
use crate::qgis::{LayoutLegend, LayoutTable};
use rustgis_data::GeometryType;

const BAR: Says = Says { what: "scale bars", ..FRAME };

/// The size a legend's title has in RustGIS for its usual text size.
const LEGEND_TITLE_PT: f64 = 12.0;
/// The most rows of a table drawn.
const MAX_ROWS: f64 = 500.0;

pub(super) fn read(v: &Value, made: &mut Making, ctx: &mut Ctx) {
    let element = match kind(v) {
        "CIMLegend" => return legend(v, made, ctx),
        "CIMTableFrame" => return table(v, made, ctx),
        k @ ("CIMScaleLine" | "CIMDoubleFillScaleBar" | "CIMSingleFillScaleBar") => scale_bar(v, k, ctx),
        "CIMMarkerNorthArrow" => north_arrow(v, ctx),
        _ => return,
    };
    ctx.seen(v);
    add(v, element, made, ctx);
}

/// Adds a surround in its box, with its frame's look, showing the map frame it names.
fn add(v: &Value, element: ElementKind, made: &mut Making, ctx: &mut Ctx) -> Option<u32> {
    let Some(at) = frame_place(v, made.units) else {
        ctx.dropped(DROPPED, "a layout element with no box".to_string());
        return None;
    };
    // A north arrow's turn is the north it was last worked out to: RustGIS's follows its frame.
    let degrees = if matches!(element, ElementKind::NorthArrow { .. }) { 0.0 } else { turn(v) };
    let id = made.add(v, turned(v, at, degrees, made.units), element)?;
    if let Some(e) = made.out.layout.element_mut(id) {
        e.set_rotation(degrees);
    }
    dress(Some(id), object(v, "graphicFrame"), made, ctx);
    made.links.push((id, word(v, "mapFrame").to_string()));
    Some(id)
}

pub(super) fn halo(look: &TextLook) -> TextHalo {
    look.halo.map_or_else(TextHalo::default, |(color, width)| TextHalo {
        on: true,
        color: Some(color),
        width: width.into(),
        damaged: false,
    })
}

/// Marks `v` and what it holds as read: the parts of an element RustGIS draws its own way.
fn settle(v: &Value, ctx: &mut Ctx, depth: usize) {
    if depth > 12 {
        return;
    }
    match v {
        Value::Object(o) => {
            ctx.seen(v);
            o.values().for_each(|c| settle(c, ctx, depth + 1));
        }
        Value::Array(a) => a.iter().take(10_000).for_each(|c| settle(c, ctx, depth + 1)),
        _ => {}
    }
}

fn scale_bar(v: &Value, bar: &str, ctx: &mut Ctx) -> ElementKind {
    let look = object(v, "labelSymbol").map(|s| text::read(s, LAYOUT_TEXT, ctx)).unwrap_or_default();
    let look_of = |key: &str, ctx: &mut Ctx| object(v, key).map(|s| text::plain(s, BAR, ctx)).unwrap_or_default();
    let (style, color, fill) = match bar {
        "CIMScaleLine" => {
            let line = look_of("lineSymbol", ctx).stroke.map_or(look.color, |(c, _)| c);
            (ScaleBarStyle::Line, line, Rgba::rgb(255, 255, 255))
        }
        "CIMSingleFillScaleBar" => {
            let p = look_of("fillSymbol", ctx);
            (ScaleBarStyle::Alternating, p.fill.or(p.stroke.map(|(c, _)| c)).unwrap_or(look.color), Rgba::rgb(255, 255, 255))
        }
        _ => {
            let (one, two) = (look_of("fillSymbol1", ctx), look_of("fillSymbol2", ctx));
            if word(v, "style") != "Alternating" {
                ctx.approximated(APPROXIMATED, "scale bars of two rows or hollow, drawn as one alternating row".to_string());
            }
            let dark = two.fill.or(two.stroke.map(|(c, _)| c)).unwrap_or(look.color);
            (ScaleBarStyle::Alternating, dark, one.fill.unwrap_or(Rgba::rgb(255, 255, 255)))
        }
    };
    // Marks and the unit's own font are RustGIS's.
    for key in ["divisionMarkSymbol", "subdivisionMarkSymbol", "midpointMarkSymbol", "unitLabelSymbol", "numberFormat"] {
        if let Some(s) = object(v, key) {
            settle(s, ctx, 0);
        }
    }
    let unit = object(v, "units").and_then(|u| num(u, "uwkid").or(num(u, "wkid"))).unwrap_or(0.0) as i64;
    let (units, factor) = match unit {
        9001 => (ScaleUnits::Meters, 1.0),
        9036 => (ScaleUnits::Kilometers, 1.0),
        9002 | 9003 => (ScaleUnits::Feet, 1.0),
        9093 | 9035 => (ScaleUnits::Miles, 1.0),
        _ => {
            ctx.approximated(APPROXIMATED, "scale bars in units RustGIS's don't have, in metres or kilometres".to_string());
            (ScaleUnits::Auto, 0.0)
        }
    };
    let count = |key: &str, most: usize| num(v, key).unwrap_or(0.0).clamp(0.0, most as f64) as usize;
    let division = num(v, "division").map(|d| d * factor).filter(|d| (MIN_SCALE_DIVISION_VALUE..=MAX_SCALE_DIVISION_VALUE).contains(d));
    let unit_label = word(v, "unitLabel").trim();
    ElementKind::ScaleBar {
        frame: 0,
        units,
        divisions: count("divisions", MAX_SCALE_DIVISIONS).max(1),
        style,
        color,
        fill,
        text_size: look.size,
        // One subdivision is the division itself.
        subdivisions: Some(count("subdivisions", MAX_SCALE_SUBDIVISIONS)).filter(|n| *n > 1).unwrap_or(0),
        divisions_before_zero: count("divisionsBeforeZero", MAX_SCALE_BEFORE_ZERO),
        label_position: match word(v, "labelPosition") {
            "Below" | "Bottom" => ScaleLabelPosition::Below,
            _ => ScaleLabelPosition::Above,
        },
        unit_label: (!unit_label.is_empty()).then(|| unit_label.chars().take(MAX_UNIT_LABEL_CHARS).collect()),
        unit_label_position: match word(v, "unitLabelPosition") {
            "Above" | "AboveLeft" | "AboveRight" | "AboveEnds" => UnitLabelPosition::Above,
            "Below" => UnitLabelPosition::Below,
            "AfterBar" | "BeforeBar" => UnitLabelPosition::AfterBar,
            _ => UnitLabelPosition::AfterLabels,
        },
        decimals: object(v, "numberFormat")
            .filter(|f| word(f, "roundingOption") == "esriRoundNumberOfDecimals" && flag(f, "zeroPad"))
            .and_then(|f| num(f, "roundingValue"))
            .map(|d| d.clamp(0.0, MAX_SCALE_DECIMALS as f64) as u8),
        // The division it was last fitted to is the one it shows.
        fit: if division.is_some() { ScaleBarFit::AdjustWidth } else { ScaleBarFit::default() },
        division_value: division,
        font: Default::default(),
        halo: halo(&look),
        font_name: look.font,
    }
}

fn north_arrow(v: &Value, ctx: &mut Ctx) -> ElementKind {
    let drawn = object(v, "pointSymbol").and_then(|s| symbol::read(s, GeometryType::Point, ctx));
    ctx.approximated(APPROXIMATED, "north arrows of ArcGIS's fonts and symbols, drawn as RustGIS's own".to_string());
    let mut arrow = ElementKind::north_arrow(0);
    if let ElementKind::NorthArrow { fill, outline, .. } = &mut arrow {
        let color = drawn.map(|d| d.symbol.fill).filter(|c| c.a() > 0).unwrap_or(Rgba::rgb(0, 0, 0));
        (*fill, *outline) = (color, color);
    }
    arrow
}

/// A legend's level `size` points high where RustGIS's usual is `usual`.
fn level(look: Option<&TextLook>, usual: f64, own_bold: bool, ink: Rgba) -> LegendLevel {
    let Some(look) = look else { return LegendLevel::default() };
    let size = (look.size / usual).clamp(*LEGEND_LEVEL_SIZE.start(), *LEGEND_LEVEL_SIZE.end());
    LegendLevel {
        bold: (look.bold != own_bold).then_some(look.bold),
        color: (look.color != ink).then_some(look.color),
        size: LegendLevel::own_size((size * 1000.0).round() / 1000.0),
    }
}

fn legend(v: &Value, made: &mut Making, ctx: &mut Ctx) {
    ctx.seen(v);
    if let Some(d) = object(v, "defaultLegendItem") {
        settle(d, ctx, 0);
    }
    let mut layers: Vec<(String, String)> = Vec::new();
    let mut hidden: Vec<String> = Vec::new();
    let (mut named, mut unnamed, mut counted, mut other) = (0usize, 0usize, false, 0usize);
    let (mut label, mut layer_name, mut patch) = (None, None, None);
    for item in list(v, "items").iter().take(1000) {
        let k = kind(item);
        if !matches!(k, "CIMHorizontalLegendItem" | "CIMVerticalLegendItem" | "CIMNestedLegendItem" | "CIMHorizontalBarLegendItem") {
            continue;
        }
        // Fonts are the legend's, taken from its first item shown.
        let shown = item.get("isVisible").and_then(Value::as_bool).unwrap_or(true);
        if shown && label.is_none() {
            let look = |key: &str, ctx: &mut Ctx| object(item, key).map(|s| text::read(s, LAYOUT_TEXT, ctx));
            label = look("labelSymbol", ctx);
            layer_name = look("layerNameSymbol", ctx);
            let side = |key: &str| num(item, key).filter(|s| *s > 0.0);
            patch = Some((side("patchWidth"), side("patchHeight")));
        }
        settle(item, ctx, 0);
        let name = word(item, "name").to_string();
        if !shown {
            hidden.push(name);
            continue;
        }
        other += usize::from(
            k != "CIMHorizontalLegendItem" || !matches!(word(item, "arrangement"), "" | "PatchLabelDescription" | "PatchDescriptionLabel"),
        );
        *(if flag(item, "showLayerName") { &mut named } else { &mut unnamed }) += 1;
        counted |= flag(item, "showCounts");
        layers.push((word(item, "layer").to_string(), name));
    }
    if other > 0 {
        ctx.approximated(APPROXIMATED, "legend items laid out otherwise than patch then label, drawn patch first".to_string());
    }
    if named > 0 && unnamed > 0 {
        ctx.approximated(APPROXIMATED, "legends naming only some of their layers, drawn naming them all".to_string());
    }
    if flag(v, "rightToLeft") {
        ctx.approximated(APPROXIMATED, "legends read right to left, drawn left to right".to_string());
    }
    let look = label.unwrap_or_default();
    let title = object(v, "titleSymbol").map(|s| text::read(s, LAYOUT_TEXT, ctx));
    // RustGIS scales a legend's patches with its text.
    let grown = (look.size / LEGEND_TEXT_PT).max(0.01);
    let (own_w, own_h) = patch.unwrap_or((None, None));
    let side = |own: Option<f64>, key: &str, usual: f64, range: std::ops::RangeInclusive<f64>| {
        (own.or(num(v, key).filter(|s| *s > 0.0)).unwrap_or(usual) * PT / grown).clamp(*range.start(), *range.end())
    };
    let mut order: Vec<String> = Vec::new();
    for (_, name) in &layers {
        if !order.contains(name) {
            order.push(name.clone());
        }
    }
    hidden.retain(|n| !order.contains(n));
    hidden.dedup();
    let element = ElementKind::Legend {
        frame: 0,
        title: if flag(v, "showTitle") { word(v, "title").chars().take(500).collect() } else { String::new() },
        all_classes: true,
        hide_other: false,
        show_no_data: false,
        exclude: hidden,
        layer_order: order,
        column_breaks: Vec::new(),
        one_row: false,
        columns: num(v, "columns").unwrap_or(1.0).clamp(1.0, MAX_LEGEND_COLUMNS as f64) as usize,
        labels: Default::default(),
        color: Some(look.color),
        text_size: look.size,
        fit: match word(v, "fittingStrategy") {
            "AdjustColumns" => LegendFit::AdjustColumns,
            "AdjustColumnsAndSize" => LegendFit::AdjustColumnsAndSize,
            "ManualColumns" => LegendFit::Manual,
            // A frame that follows its rows has the size they took: a little more shrinks to it.
            _ => LegendFit::AdjustSize,
        },
        show_layer_names: if named > 0 { LayerNames::Shown } else { LayerNames::Hidden },
        class_labels: Default::default(),
        hidden_classes: Default::default(),
        headings: Default::default(),
        class_details: Default::default(),
        patches: Default::default(),
        show_counts: if counted { crate::layout::FeatureCounts::Shown } else { Default::default() },
        subtitle: String::new(),
        sizes: Default::default(),
        patch_width: side(own_w, "defaultPatchWidth", 24.0, LEGEND_PATCH_WIDTH_RANGE),
        patch_height: side(own_h, "defaultPatchHeight", 12.0, LEGEND_PATCH_HEIGHT_RANGE),
        patch_shape: Default::default(),
        wrap_width: None,
        font: Default::default(),
        styles: LegendStyles {
            title: level(title.as_ref(), LEGEND_TITLE_PT * grown, true, look.color),
            layer: level(layer_name.as_ref(), look.size, true, look.color),
            label: LegendLevel { bold: look.bold.then_some(true), ..LegendLevel::default() },
            damaged: false,
        },
        halo: halo(&look),
        font_name: look.font,
    };
    if let Some(id) = add(v, element, made, ctx) {
        made.out.legends.push(LayoutLegend { element: id, layers });
    }
}

fn table(v: &Value, made: &mut Making, ctx: &mut Ctx) {
    ctx.seen(v);
    let mut fields: Vec<(f64, &Value)> = list(v, "fields")
        .iter()
        .filter(|f| kind(f) == "CIMTableFrameField")
        .take(500)
        .enumerate()
        .map(|(i, f)| (num(f, "fieldOrder").unwrap_or(i as f64), f))
        .collect();
    fields.sort_by(|a, b| a.0.total_cmp(&b.0));
    for key in ["defaultTableFrameField", "headingBackgroundSymbol", "headingBorderSymbol", "headingLineSymbol"] {
        if let Some(d) = object(v, key) {
            settle(d, ctx, 0);
        }
    }
    for (_, f) in &fields {
        settle(f, ctx, 0);
    }
    let shown: Vec<&Value> = fields.iter().map(|(_, f)| *f).filter(|f| flag(f, "isVisible")).collect();
    let look = shown.first().and_then(|f| object(f, "textSymbol")).map(|s| text::read(s, LAYOUT_TEXT, ctx)).unwrap_or_default();
    let mut sorts: Vec<&Value> = fields.iter().map(|(_, f)| *f).filter(|f| !matches!(word(f, "sortInfo"), "" | "None")).collect();
    sorts.sort_by(|a, b| num(a, "sortOrder").unwrap_or(0.0).total_cmp(&num(b, "sortOrder").unwrap_or(0.0)));
    if sorts.len() > 1 || !word(v, "customWhereClause").is_empty() {
        ctx.dropped(DROPPED, "table frames sorted by several fields or filtered by a clause of their own".to_string());
    }
    let sort = sorts.first();
    let height = frame_place(v, made.units).map_or(0.0, |(_, _, _, h)| h);
    let rows = (height / (look.size * 1.6 * MM_PER_PT).max(0.5)).clamp(1.0, MAX_ROWS) as usize;
    ctx.approximated(APPROXIMATED, "table frames' column widths, lines and backgrounds, drawn as RustGIS's tables".to_string());
    let element = ElementKind::Table {
        frame: 0,
        layer: String::new(),
        rows,
        color: Some(look.color),
        fields: shown.iter().map(|f| word(f, "name").to_string()).collect(),
        text_size: look.size,
        header: v.get("showHeadings").and_then(Value::as_bool).unwrap_or(true),
        sort: sort.map(|f| word(f, "name").to_string()),
        descending: sort.is_some_and(|f| word(f, "sortInfo").to_ascii_lowercase().starts_with("desc")),
        selected_only: false,
        in_frame_only: word(v, "fillingStrategy") == "ShowVisibleRows",
    };
    if let Some(element) = add(v, element, made, ctx) {
        made.out.tables.push(LayoutTable { element, layer: usize::MAX, uri: Some(word(v, "mapMemberURI").to_string()) });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{frame, layout, ring};
    use super::*;
    use serde_json::json;

    fn font(height: f64) -> Value {
        json!({"type": "CIMSymbolReference", "symbol": {"type": "CIMTextSymbol", "fontFamilyName": "Tahoma", "fontStyleName": "Regular", "height": height}})
    }

    #[test]
    fn a_scale_line_keeps_its_divisions() {
        let bar = json!({"type": "CIMScaleLine", "name": "Bar", "visible": true, "frame": ring(1.0, 1.0, 3.0, 1.5), "mapFrame": "B",
            "division": 100, "divisions": 2, "subdivisions": 4, "units": {"uwkid": 9093}, "unitLabel": "Miles",
            "unitLabelPosition": "AfterLabels", "labelPosition": "Above", "labelSymbol": font(10.0)});
        let (l, notes) = layout(json!([bar, frame("A"), frame("B")]));
        assert_eq!(notes, 0);
        let ElementKind::ScaleBar { frame, units, divisions, subdivisions, division_value, text_size, style, .. } =
            &l.layout.elements[0].kind
        else {
            panic!("a scale bar")
        };
        assert_eq!((*frame, *units, *divisions, *subdivisions), (l.layout.elements[2].id, ScaleUnits::Miles, 2, 4));
        assert_eq!((*division_value, *text_size, *style), (Some(100.0), 10.0, ScaleBarStyle::Line));
    }

    #[test]
    fn a_double_scale_bar_is_said() {
        let bar = |style: &str| json!({"type": "CIMDoubleFillScaleBar", "frame": ring(1.0, 1.0, 3.0, 1.5), "units": {"uwkid": 9001}, "style": style, "division": 5});
        assert_eq!(layout(json!([frame("A"), bar("Alternating")])).1, 0);
        assert_eq!(layout(json!([frame("A"), bar("DoubleAlternating")])).1, 1);
        // With no map frame to measure, it is left out.
        let (l, notes) = layout(json!([bar("Alternating")]));
        assert_eq!((l.layout.elements.len(), notes), (0, 1));
    }

    #[test]
    fn a_legend_lists_the_layers_it_shows() {
        let item = |name: &str, shown: bool| {
            json!({"type": "CIMHorizontalLegendItem", "name": name, "layer": format!("CIMPATH=m/{name}.json"), "isVisible": shown,
                "showLabels": true, "labelSymbol": font(12.0), "arrangement": "PatchLabelDescription"})
        };
        let v = json!({"type": "CIMLegend", "visible": true, "frame": ring(1.0, 1.0, 3.0, 4.0), "title": "Key", "showTitle": true,
            "titleSymbol": font(16.0), "columns": 2, "fittingStrategy": "AdjustColumnsAndSize", "defaultPatchWidth": 24,
            "defaultPatchHeight": 12, "items": [item("a", true), item("b", false), item("c", true)]});
        let (l, notes) = layout(json!([frame("A"), v]));
        assert_eq!(notes, 0);
        let ElementKind::Legend { title, layer_order, exclude, columns, text_size, show_layer_names, styles, patch_width, .. } =
            &l.layout.elements[1].kind
        else {
            panic!("a legend")
        };
        assert_eq!((title.as_str(), layer_order.join(","), exclude.join(",")), ("Key", "a,c".into(), "b".into()));
        assert_eq!((*columns, *text_size, *show_layer_names), (2, 12.0, LayerNames::Hidden));
        assert_eq!((styles.title.size, styles.title.bold), (None, Some(false)));
        // 24 points, as the legend scales them with its text.
        assert!((patch_width * 12.0 / 9.0 - 32.0).abs() < 1e-9);
        assert_eq!(l.legends[0].layers[1], ("CIMPATH=m/c.json".to_string(), "c".to_string()));
    }

    #[test]
    fn a_table_lists_its_fields_in_order() {
        let field = |name: &str, order: usize, sort: &str| json!({"type": "CIMTableFrameField", "name": name, "isVisible": true, "fieldOrder": order, "sortInfo": sort});
        let v = json!({"type": "CIMTableFrame", "frame": ring(1.0, 1.0, 3.0, 4.0), "mapMemberURI": "CIMPATH=m/a.json",
            "fields": [field("B", 1, "Desc"), field("A", 0, "None")]});
        let (l, _) = layout(json!([frame("A"), v]));
        let ElementKind::Table { fields, sort, descending, .. } = &l.layout.elements[1].kind else { panic!("a table") };
        assert_eq!((fields.join(","), sort.as_deref(), *descending), ("A,B".into(), Some("B"), true));
        assert_eq!(l.tables[0].uri.as_deref(), Some("CIMPATH=m/a.json"));
    }

    #[test]
    fn a_north_arrow_ignores_the_turn_it_was_worked_out_to() {
        let v =
            json!({"type": "CIMMarkerNorthArrow", "rotation": 0.4, "rotationCenter": {"x": 1, "y": 1}, "frame": ring(1.0, 1.0, 2.0, 2.0)});
        let (l, notes) = layout(json!([frame("A"), v]));
        assert_eq!((l.layout.elements[1].rotation, notes), (0.0, 1));
    }
}
