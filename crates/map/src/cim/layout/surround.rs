//! Legends, scale bars, north arrows and tables.

use serde_json::Value;

use super::{APPROXIMATED, DROPPED, FRAME, MM_PER_PT, Making, dress, frame_place, settle, turn, turned};
use crate::Rgba;
use crate::cim::labels::text::{self, LAYOUT_TEXT, Says, TextLook, flag, list, num, object, word};
use crate::cim::{Ctx, PT, kind, symbol};
use crate::layout::{
    ElementKind, LEGEND_LEVEL_SIZE, LEGEND_PATCH_HEIGHT_RANGE, LEGEND_PATCH_WIDTH_RANGE, LEGEND_TEXT_PT, LayerNames, LegendFit,
    LegendLevel, LegendSpacing, LegendStyles, MAX_LEGEND_COLUMNS, MAX_SCALE_BEFORE_ZERO, MAX_SCALE_DECIMALS, MAX_SCALE_DIVISION_VALUE,
    MAX_SCALE_DIVISIONS, MAX_SCALE_SUBDIVISIONS, MAX_UNIT_LABEL_CHARS, MIN_SCALE_DIVISION_VALUE, ScaleBarFit, ScaleBarStyle,
    ScaleLabelPosition, ScaleMarks, ScaleUnits, TextHalo, UnitLabelPosition,
};
use crate::qgis::{LayoutLegend, LayoutTable, ListedLayer};
use rustgis_data::GeometryType;

const BAR: Says = Says { what: "scale bars", ..FRAME };

/// The size a legend's title has in RustGIS for its usual text size.
const LEGEND_TITLE_PT: f64 = 12.0;
/// The size a class's label has in RustGIS where a legend's text is [`LEGEND_TEXT_PT`].
const LEGEND_LABEL_PT: f64 = 8.5;
/// How wide and how tall the usual arrow of ESRI North is, in character sizes.
const ARROW: (f64, f64) = (0.333, 0.692);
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
    let Some(mut at) = frame_place(v, made.units) else {
        ctx.dropped(DROPPED, "a layout element with no box".to_string());
        return None;
    };
    if let (ElementKind::NorthArrow { .. }, Some((175, size))) = (&element, glyph(v)) {
        // The usual arrow has its character's size, about the middle of a frame that can be older.
        let (w, h) = (size * ARROW.0 * MM_PER_PT, size * ARROW.1 * MM_PER_PT);
        at = (at.0 + (at.2 - w) / 2.0, at.1 + (at.3 - h) / 2.0, w, h);
    }
    // A north arrow's turn is the north it was last worked out to, its frame's own turn included.
    let degrees = turn(v);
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
            if !matches!(word(v, "style"), "" | "Alternating" | "DoubleAlternating") {
                ctx.approximated(APPROXIMATED, "scale bars drawn hollow, drawn as alternating".to_string());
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
    let size = |key: &str, usual: f64| num(v, key).unwrap_or(usual).max(0.0);
    let line = look_of(if bar == "CIMScaleLine" { "lineSymbol" } else { "frameSymbol" }, ctx).stroke;
    let shows = |what: &str| word(v, "markFrequency").contains(what);
    if !matches!(word(v, "markFrequency"), "" | "None" | "Divisions" | "DivisionsAndSubdivisions")
        || !matches!(word(v, "labelFrequency"), "" | "Divisions" | "DivisionsAndFirstMidpoint")
        || word(v, "markPosition").starts_with("On")
    {
        ctx.approximated(APPROXIMATED, "where a scale bar has its numbers and marks".to_string());
    }
    let marks = ScaleMarks {
        // (A mark is as wide as the bar's line.)
        division: if bar == "CIMScaleLine" && word(v, "markFrequency") != "None" { size("divisionMarkHeight", 7.0) } else { 0.0 },
        subdivision: if bar == "CIMScaleLine" && shows("Subdivision") { size("subdivisionMarkHeight", 5.0) } else { 0.0 },
        width: line.map_or(1.0, |(_, w)| w),
        bar: size("barHeight", 10.0),
        double: word(v, "style").starts_with("Double"),
        gap: size("labelGap", 3.0),
        unit_gap: size("unitLabelGap", 3.0),
        midpoint: word(v, "labelFrequency").contains("FirstMidpoint"),
    };
    let under = |key: &str| matches!(word(v, key), "Below" | "Bottom");
    if bar == "CIMScaleLine" && under("markPosition") != under("labelPosition") && marks.division > 0.0 {
        ctx.approximated(APPROXIMATED, "scale lines whose marks point away from their numbers, drawn towards them".to_string());
    }
    let unit = v.get("units").and_then(super::unit_code).unwrap_or(0);
    if let Some(u) = object(v, "units") {
        ctx.seen(u);
    }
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
        marks: Some(marks),
    }
}

fn north_arrow(v: &Value, ctx: &mut Ctx) -> ElementKind {
    let drawn = object(v, "pointSymbol").and_then(|s| symbol::read(s, GeometryType::Point, ctx));
    if let Some(s) = object(v, "pointSymbol") {
        settle(s, ctx, 0);
    }
    ctx.approximated(APPROXIMATED, "north arrows of ArcGIS's fonts and symbols, drawn as RustGIS's own".to_string());
    // ESRI North's 174 is a compass rose; most others are arrowheads.
    let rose = glyph(v).is_some_and(|(code, _)| code == 174);
    let mut arrow = ElementKind::north_arrow(0);
    if let ElementKind::NorthArrow { fill, outline, style, .. } = &mut arrow {
        *style = if rose { crate::layout::ArrowStyle::Star } else { crate::layout::ArrowStyle::Solid };
        let color = drawn.map(|d| d.symbol.fill).filter(|c| c.a() > 0).unwrap_or(Rgba::rgb(0, 0, 0));
        (*fill, *outline) = (color, color);
    }
    arrow
}

/// The character of ESRI North a north arrow is drawn with, and its size in points.
fn glyph(v: &Value) -> Option<(i64, f64)> {
    let symbol = object(v, "pointSymbol").and_then(|s| object(s, "symbol"))?;
    let marker =
        list(symbol, "symbolLayers").iter().find(|l| kind(l) == "CIMCharacterMarker" && word(l, "fontFamilyName") == "ESRI North")?;
    Some((num(marker, "characterIndex")? as i64, num(marker, "size").filter(|s| *s > 0.0)?))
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
    let mut layers: Vec<ListedLayer> = Vec::new();
    let mut hidden: Vec<String> = Vec::new();
    let (mut named, mut counted, mut broken, mut other) = (0usize, false, false, 0usize);
    let (mut label, mut layer_name, mut heading, mut group, mut patch) = (None, None, None, None, None);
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
            heading = look("headingSymbol", ctx);
            group = look("groupLayerNameSymbol", ctx).filter(|_| flag(item, "showGroupLayerName"));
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
        let shows = flag(item, "showLayerName");
        named += usize::from(shows);
        broken |= flag(item, "newColumn");
        counted |= flag(item, "showCounts");
        layers.push(ListedLayer {
            uri: word(item, "layer").to_string(),
            name,
            label: None,
            unnamed: !shows,
            headed: flag(item, "showHeading"),
            heading: None,
            grouped: flag(item, "showGroupLayerName"),
            group: None,
        });
    }
    if other > 0 {
        ctx.approximated(APPROXIMATED, "legend items laid out otherwise than patch then label, drawn patch first".to_string());
    }
    if broken {
        ctx.approximated(APPROXIMATED, "legend items that start a column, placed where the columns fill".to_string());
    }
    if flag(v, "rightToLeft") {
        ctx.approximated(APPROXIMATED, "legends read right to left, drawn left to right".to_string());
    }
    let look = label.unwrap_or_default();
    // RustGIS draws a class's label a little smaller than the legend's text size.
    let text_size = look.size * LEGEND_TEXT_PT / LEGEND_LABEL_PT;
    let title = object(v, "titleSymbol").map(|s| text::read(s, LAYOUT_TEXT, ctx));
    // RustGIS scales a legend's patches with its text.
    let grown = (text_size / LEGEND_TEXT_PT).max(0.01);
    let (own_w, own_h) = patch.unwrap_or((None, None));
    let side = |own: Option<f64>, key: &str, usual: f64, range: std::ops::RangeInclusive<f64>| {
        (own.or(num(v, key).filter(|s| *s > 0.0)).unwrap_or(usual) * PT / grown).clamp(*range.start(), *range.end())
    };
    let mut order: Vec<String> = Vec::new();
    for ListedLayer { name, .. } in &layers {
        if !order.contains(name) {
            order.push(name.clone());
        }
    }
    hidden.retain(|n| !order.contains(n));
    hidden.dedup();
    let gap = |key: &str| num(v, key).unwrap_or(5.0).max(0.0);
    let spacing = LegendSpacing {
        text_size,
        title: gap("titleGap"),
        name: gap("layerNameGap"),
        class: gap("classGap"),
        item: gap("itemGap"),
        patch: gap("patchGap"),
        column: gap("horizontalItemGap"),
        min_text: num(v, "minFontSize").unwrap_or(4.0),
        unnamed: Vec::new(),
        over: Vec::new(),
        // Of the two kinds of heading, those of the groups, where the first item shows its own.
        over_text: group.as_ref().or(heading.as_ref()).map_or(look.size, |h: &text::TextLook| h.size),
        over_gap: gap(if group.is_some() { "groupLayerNameGap" } else { "headingGap" }),
        groups: Vec::new(),
        bare: Vec::new(),
    };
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
        text_size,
        fit: match word(v, "fittingStrategy") {
            "AdjustColumns" => LegendFit::AdjustColumns,
            "AdjustColumnsAndSize" => LegendFit::AdjustColumnsAndSize,
            "ManualColumns" => LegendFit::Manual,
            "AdjustSize" | "AdjustFontSize" => LegendFit::AdjustSize,
            // A frame that follows its rows has the size they took.
            _ => LegendFit::Manual,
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
        spacing: Some(Box::new(spacing)),
        wrap_width: None,
        font: Default::default(),
        styles: LegendStyles {
            title: level(title.as_ref(), LEGEND_TITLE_PT * grown, true, look.color),
            layer: level(layer_name.as_ref(), text_size, true, look.color),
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
            "unitLabelPosition": "AfterLabels", "labelPosition": "Above", "labelSymbol": font(10.0),
            "divisionMarkHeight": 6, "subdivisionMarkHeight": 4, "markFrequency": "DivisionsAndSubdivisions", "labelGap": 2});
        let (l, notes) = layout(json!([bar, frame("A"), frame("B")]));
        assert_eq!(notes, 0);
        let marks = match &l.layout.elements[0].kind {
            ElementKind::ScaleBar { marks: Some(m), .. } => (m.division, m.subdivision, m.gap),
            _ => panic!("marks"),
        };
        assert_eq!(marks, (6.0, 4.0, 2.0));
        let ElementKind::ScaleBar { frame, units, divisions, subdivisions, division_value, text_size, style, .. } =
            &l.layout.elements[0].kind
        else {
            panic!("a scale bar")
        };
        assert_eq!((*frame, *units, *divisions, *subdivisions), (l.layout.elements[2].id, ScaleUnits::Miles, 2, 4));
        assert_eq!((*division_value, *text_size, *style), (Some(100.0), 10.0, ScaleBarStyle::Line));
    }

    #[test]
    fn a_double_scale_bar_has_two_rows() {
        let bar = |style: &str| json!({"type": "CIMDoubleFillScaleBar", "frame": ring(1.0, 1.0, 3.0, 1.5), "units": {"uwkid": 9001}, "style": style, "division": 5});
        assert_eq!(layout(json!([frame("A"), bar("Alternating")])).1, 0);
        let (l, notes) = layout(json!([frame("A"), bar("DoubleAlternating")]));
        assert!(matches!(&l.layout.elements[1].kind, ElementKind::ScaleBar { marks: Some(m), .. } if m.double) && notes == 0);
        assert_eq!(layout(json!([frame("A"), bar("Hollow")])).1, 1);
        // With no map frame to measure, it is left out.
        let (l, notes) = layout(json!([bar("Alternating")]));
        assert_eq!((l.layout.elements.len(), notes), (0, 1));
    }

    #[test]
    fn a_legend_lists_the_layers_it_shows() {
        let item = |name: &str, shown: bool| {
            json!({"type": "CIMHorizontalLegendItem", "name": name, "layer": format!("CIMPATH=m/{name}.json"), "isVisible": shown,
                "showLabels": true, "showHeading": name == "a", "headingSymbol": font(9.0), "labelSymbol": font(12.0), "arrangement": "PatchLabelDescription"})
        };
        let v = json!({"type": "CIMLegend", "visible": true, "frame": ring(1.0, 1.0, 3.0, 4.0), "title": "Key", "showTitle": true,
            "titleSymbol": font(16.0), "columns": 2, "classGap": 3, "itemGap": 7, "fittingStrategy": "AdjustColumnsAndSize", "defaultPatchWidth": 24,
            "defaultPatchHeight": 12, "items": [item("a", true), item("b", false), item("c", true)]});
        let (l, notes) = layout(json!([frame("A"), v]));
        assert_eq!(notes, 0);
        let ElementKind::Legend { title, layer_order, exclude, columns, text_size, show_layer_names, styles, patch_width, spacing, .. } =
            &l.layout.elements[1].kind
        else {
            panic!("a legend")
        };
        assert_eq!((title.as_str(), layer_order.join(","), exclude.join(",")), ("Key", "a,c".into(), "b".into()));
        assert_eq!((*columns, *show_layer_names), (2, LayerNames::Hidden));
        // A class's label comes out at its 12 points.
        assert!((text_size * LEGEND_LABEL_PT / LEGEND_TEXT_PT - 12.0).abs() < 1e-9);
        // 16 points, beside labels of 12.
        assert_eq!((styles.title.size, styles.title.bold), (Some(0.944), Some(false)));
        // 24 points, as the legend scales them with its text.
        assert!((patch_width * text_size / LEGEND_TEXT_PT - 32.0).abs() < 1e-9);
        assert!(l.legends[0].layers[0].headed && !l.legends[0].layers[1].headed && l.legends[0].layers[1].unnamed);
        let gaps = spacing.as_deref().map(|s| (s.class, s.item, s.patch, s.over_text));
        assert_eq!(gaps, Some((3.0, 7.0, 5.0, 9.0)));
        assert_eq!((l.legends[0].layers[1].uri.as_str(), l.legends[0].layers[1].name.as_str()), ("CIMPATH=m/c.json", "c"));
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
    fn a_scale_line_is_as_wide_as_its_symbol() {
        let stroke =
            json!({"type": "CIMSolidStroke", "enable": true, "width": 1.5, "color": {"type": "CIMRGBColor", "values": [0, 0, 0, 100]}});
        let v = json!({"type": "CIMScaleLine", "frame": ring(1.0, 1.0, 5.0, 2.0),
            "lineSymbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMLineSymbol", "symbolLayers": [stroke]}}});
        let (l, _) = layout(json!([frame("A"), v]));
        let ElementKind::ScaleBar { marks: Some(marks), .. } = &l.layout.elements[1].kind else { panic!("a scale bar") };
        assert!((marks.width - 1.5).abs() < 1e-6, "{}", marks.width);
    }

    #[test]
    fn a_north_arrow_keeps_the_turn_it_was_worked_out_to() {
        let v =
            json!({"type": "CIMMarkerNorthArrow", "rotation": 0.4, "rotationCenter": {"x": 1, "y": 1}, "frame": ring(1.0, 1.0, 2.0, 2.0)});
        let (l, notes) = layout(json!([frame("A"), v]));
        let turned = l.layout.elements[1].rotation.rem_euclid(360.0);
        assert!((turned - 344.6).abs() < 1e-3 && notes == 1, "{turned} {notes}");
    }

    #[test]
    fn a_usual_north_arrow_has_its_characters_size() {
        let arrow = |code: i64| {
            let marker = json!({"type": "CIMCharacterMarker", "fontFamilyName": "ESRI North", "characterIndex": code, "size": 72});
            let v = json!({"type": "CIMMarkerNorthArrow", "frame": ring(1.0, 1.0, 5.0, 3.0),
                "pointSymbol": {"symbol": {"type": "CIMPointSymbol", "symbolLayers": [marker]}}});
            let e = layout(json!([frame("A"), v])).0.layout.elements.remove(1);
            let ElementKind::NorthArrow { style, .. } = e.kind else { panic!("a north arrow") };
            (style, e.x + e.w / 2.0, e.w, e.h)
        };
        let (style, middle, w, h) = arrow(175);
        assert_eq!(style, crate::layout::ArrowStyle::Solid);
        assert!((middle - 76.2).abs() < 1e-6 && (w - 25.4 * ARROW.0).abs() < 1e-6 && (h - 25.4 * ARROW.1).abs() < 1e-6);
        let (style, _, w, _) = arrow(174);
        assert!(style == crate::layout::ArrowStyle::Star && (w - 101.6).abs() < 1e-6);
    }
}
