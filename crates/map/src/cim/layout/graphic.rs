//! `CIMGraphicElement`s: texts, rectangles and other polygons, lines, points and pictures.

use serde_json::Value;

use super::surround::halo;
use super::{APPROXIMATED, CLEAR, DROPPED, FRAME, MM_PER_PT, Making, Place, bounds, dress, dynamic, place, point, settle, turn, turned};
use crate::cim::labels::expression::untagged;
use crate::cim::labels::text::{self, LAYOUT_TEXT, Says, TextLook, list, num, object, word};
use crate::cim::{Ctx, PT, kind, symbol};
use crate::layout::{
    ElementKind, LineDir, LineHead, MAX_LETTER_SPACING, MAX_TEXT_CHARS, MIN_LETTER_SPACING, TextAlign, TextCase, TextVAlign,
};
use crate::qgis::LayoutPicture;
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;

const SHAPE: Says = Says { what: "layout shapes", ..FRAME };

/// The most edges of a line or polygon drawn, each a line of its own.
const MAX_EDGES: usize = 200;
/// The distance between two lines of a layout's text in RustGIS, in text sizes.
const PITCH: f64 = 1.25;
/// The same in ArcGIS for its usual fonts, their ascent and descent.
const ARCGIS_PITCH: f64 = 1.2;
/// How far usual fonts reach below their baseline, in text sizes.
const DESCENT: f64 = 0.21;

pub(super) fn read(v: &Value, made: &mut Making, ctx: &mut Ctx) {
    let Some(g) = object(v, "graphic") else { return };
    let k = kind(g);
    if !matches!(
        k,
        "CIMTextGraphic" | "CIMParagraphTextGraphic" | "CIMPolygonGraphic" | "CIMLineGraphic" | "CIMPointGraphic" | "CIMPictureGraphic"
    ) {
        return;
    }
    ctx.seen(v);
    ctx.seen(g);
    // The set of editing hints of a text.
    if let Some(a) = object(g, "attributes").filter(|a| kind(a) == "PropertySet") {
        ctx.seen(a);
    }
    if !matches!(word(g, "blendingMode"), "" | "Alpha") || num(g, "transparency").is_some_and(|t| t > 0.0) {
        ctx.dropped(DROPPED, "blending and transparency of layout graphics".to_string());
    }
    if !list(g, "leaders").is_empty() {
        ctx.dropped(DROPPED, "leader lines of layout texts".to_string());
    }
    match k {
        "CIMTextGraphic" => point_text(v, g, made, ctx),
        "CIMParagraphTextGraphic" => paragraph(v, g, made, ctx),
        "CIMPolygonGraphic" => polygon(v, g, made, ctx),
        "CIMLineGraphic" => line(v, g, made, ctx),
        "CIMPointGraphic" => marker(v, g, made, ctx),
        _ => picture(v, g, made, ctx),
    }
}

/// What a text with dynamic parts last read, where the file keeps it.
fn last_shown(g: &Value) -> Option<&str> {
    let items = list(object(g, "attributes")?, "propertySetItems");
    let at = items.iter().step_by(2).position(|k| k.as_str() == Some("ParsedText"))?;
    items.get(at * 2 + 1)?.as_str().filter(|t| !t.trim().is_empty())
}

/// A text's words and look.
fn words(g: &Value, made: &Making, ctx: &mut Ctx) -> (String, TextLook) {
    let mut look = object(g, "symbol").map(|s| text::read(s, LAYOUT_TEXT, ctx)).unwrap_or_default();
    let mut d = dynamic::read(word(g, "text"), made.page_name.as_deref());
    if let Some(shown) = last_shown(g).filter(|_| !d.dropped.is_empty()) {
        // What a table's text came to when the file was saved stands for what isn't worked out.
        d = dynamic::Dynamic { text: dynamic::own(shown), ..Default::default() };
        ctx.approximated(APPROXIMATED, "dynamic text of a layout as it read when the file was saved".to_string());
    }
    for what in &d.dropped {
        ctx.dropped(DROPPED, format!("dynamic text of a layout: {what}"));
    }
    for what in &d.approximated {
        ctx.approximated(APPROXIMATED, format!("dynamic text of a layout in RustGIS's own format: {what}"));
    }
    let (text, bold, italic, tags) = untagged(&d.text);
    if tags > 0 {
        ctx.dropped(DROPPED, "text formatting tags inside a layout's text".to_string());
    }
    (look.bold, look.italic) = (look.bold || bold, look.italic || italic);
    let mut text = text.replace("\r\n", "\n").replace('\r', "\n");
    if text.chars().count() > MAX_TEXT_CHARS {
        text = text.chars().take(MAX_TEXT_CHARS).collect();
        ctx.dropped(DROPPED, format!("the end of a layout's text past {MAX_TEXT_CHARS} characters"));
    }
    (text, look)
}

fn text_element(text: String, look: &TextLook, wrap: bool, degrees: f64) -> ElementKind {
    let several = wrap || text.contains('\n');
    let mut made = ElementKind::text(text, look.size, look.color, look.bold);
    if let ElementKind::Text {
        italic,
        align,
        justify,
        letter_spacing,
        font_name,
        rotation,
        wrap: wraps,
        valign,
        line_spacing,
        case,
        halo: behind,
        ..
    } = &mut made
    {
        *italic = look.italic;
        *align = match look.across.as_str() {
            "Center" => TextAlign::Center,
            "Right" => TextAlign::Right,
            _ => TextAlign::Left,
        };
        *justify = wrap && look.across == "Justify";
        *letter_spacing = look.spacing.clamp(MIN_LETTER_SPACING, MAX_LETTER_SPACING);
        font_name.clone_from(&look.font);
        *rotation = degrees;
        *wraps = wrap;
        *valign = match look.down.as_str() {
            "Top" => TextVAlign::Top,
            "Center" => TextVAlign::Middle,
            _ => TextVAlign::Bottom,
        };
        if several {
            let pitch = (ARCGIS_PITCH + look.line_gap / look.size.max(1.0)) / PITCH;
            *line_spacing = crate::layout::line_spacing_in_range((pitch * 1000.0).round() / 1000.0);
        }
        *case = if look.capitals { TextCase::Upper } else { TextCase::None };
        *behind = halo(look);
    }
    made
}

/// A text's height, in millimetres, in RustGIS.
fn text_height(text: &str, size: f64) -> f64 {
    text.split('\n').count().max(1) as f64 * size * PITCH * MM_PER_PT
}

/// A text at a point, which its alignment says the side of.
fn point_text(v: &Value, g: &Value, made: &mut Making, ctx: &mut Ctx) {
    let Some(at) = g.get("shape").and_then(point) else {
        ctx.dropped(DROPPED, "a layout's text along a line".to_string());
        return;
    };
    let (text, look) = words(g, made, ctx);
    // The element's turn is also its symbol's angle.
    let degrees = if turn(v) != 0.0 { turn(v) } else { crate::layout::rotation(0.0 - look.angle) };
    let [px, py] = made.units.at(at);
    let [ox, oy] = look.offset.map(|o| o * MM_PER_PT);
    // The box only holds the text: its width, estimated, moves neither its aligned edge nor what
    // it is turned about.
    let widest = text.split('\n').map(|l| l.chars().count()).max().unwrap_or(0).max(1) as f64;
    let (w, h) = (widest * look.size * 0.6 * MM_PER_PT, text_height(&text, look.size));
    let dx = match look.across.as_str() {
        "Center" => 0.0,
        "Right" => -w / 2.0,
        _ => w / 2.0,
    } + ox;
    let dy = match look.down.as_str() {
        "Top" => h / 2.0,
        "Center" => 0.0,
        "Baseline" => -h / 2.0 + DESCENT * look.size * MM_PER_PT,
        _ => -h / 2.0,
    } + oy;
    let (s, c) = degrees.to_radians().sin_cos();
    let at = (px + dx * c - dy * s - w / 2.0, py + dx * s + dy * c - h / 2.0, w, h);
    let boxed = look.background.is_some();
    let id = made.add(v, at, text_element(text, &look, false, degrees));
    if boxed && id.is_some() {
        ctx.dropped(DROPPED, "the callout boxes behind layout texts".to_string());
    }
}

/// A text in a box.
fn paragraph(v: &Value, g: &Value, made: &mut Making, ctx: &mut Ctx) {
    let (text, look) = words(g, made, ctx);
    let Some(b) = object(g, "shape").and_then(bounds) else {
        ctx.dropped(DROPPED, "a layout's text with no box".to_string());
        return;
    };
    if word(object(g, "shape").unwrap_or(g), "type").is_empty() && object(g, "shape").is_some_and(|s| s.get("curveRings").is_some()) {
        ctx.approximated(APPROXIMATED, "texts filling a curved shape, drawn in its box".to_string());
    }
    if num(g, "columnCount").is_some_and(|c| c > 1.0) {
        ctx.approximated(APPROXIMATED, "texts in several columns, drawn in one".to_string());
    }
    let degrees = turn(v);
    let mut at = place(b, made.units);
    let framed = object(g, "frame");
    let inset = num(g, "margin").unwrap_or(0.0).max(0.0) * MM_PER_PT;
    if inset * 2.0 < at.2 && inset * 2.0 < at.3 {
        at = (at.0 + inset, at.1 + inset, at.2 - 2.0 * inset, at.3 - 2.0 * inset);
    }
    let need = text_height(&text, look.size);
    let id = made.add(v, turned(v, at, degrees, made.units), text_element(text, &look, true, degrees));
    dress(id, framed, made, ctx);
    let Some(e) = id.and_then(|id| made.out.layout.element_mut(id)) else { return };
    // `Bottom` is what every text symbol says, and ArcGIS fills a box from its top with it.
    if let ElementKind::Text { valign, .. } = &mut e.kind
        && *valign == TextVAlign::Bottom
    {
        *valign = TextVAlign::Top;
    }
    if let Some(back) = &mut e.background {
        back.padding = (back.padding + inset).min(crate::layout::MAX_BACKGROUND_PADDING);
    } else if degrees == 0.0 && e.h < need {
        // RustGIS leaves out lines past the box, which nothing here shows.
        let room = need - e.h;
        e.y -= match look.down.as_str() {
            "Center" => room / 2.0,
            _ => 0.0,
        };
        e.h = need;
    }
}

fn polygon(v: &Value, g: &Value, made: &mut Making, ctx: &mut Ctx) {
    let look = object(g, "symbol").map(|s| text::plain(s, SHAPE, ctx)).unwrap_or_default();
    let Some(shape) = object(g, "polygon") else { return };
    let (outline, width) = look.stroke.map_or((CLEAR, 0.0), |(c, w)| (c, w * PT));
    let fill = look.fill.unwrap_or(CLEAR);
    if let Some((circle, exact)) = round(shape) {
        if !exact {
            ctx.approximated(APPROXIMATED, "curved shapes of a layout, drawn as ellipses".to_string());
        }
        made.add(v, place(circle, made.units), ElementKind::Ellipse { fill, outline, width, dash: None });
        return;
    }
    let rings = list(shape, "rings");
    let Some(b) = bounds(shape) else {
        ctx.dropped(DROPPED, "a layout's shape with no outline".to_string());
        return;
    };
    if rings.len() == 1 && rings.first().is_some_and(|r| is_box(r, b)) {
        let id = made.add(v, place(b, made.units), ElementKind::Rectangle { fill, outline, width, radius: 0.0, dash: None });
        dress(id, object(g, "frame"), made, ctx);
        return;
    }
    if fill.a() > 0 {
        ctx.dropped(DROPPED, "the fills of a layout's many-sided shapes".to_string());
    }
    if width > 0.0 {
        edges(v, rings, (outline, width), made, ctx);
    }
}

/// Whether a ring goes round its bounds, corner to corner.
fn is_box(ring: &Value, b: [f64; 4]) -> bool {
    let Some(points) = ring.as_array().filter(|r| matches!(r.len(), 4 | 5)) else { return false };
    let near = |a: f64, b: f64, side: f64| (a - b).abs() <= side.abs() * 1e-6 + 1e-9;
    let (w, h) = (b[2] - b[0], b[3] - b[1]);
    let corner = |p: [f64; 2]| {
        let across = if near(p[0], b[0], w) { Some(0) } else { near(p[0], b[2], w).then_some(1) }?;
        let up = if near(p[1], b[1], h) { Some(0) } else { near(p[1], b[3], h).then_some(1) }?;
        Some((across, up))
    };
    let corners: Option<Vec<(i32, i32)>> = points.iter().take(4).map(|p| corner(point(p)?)).collect();
    // Each corner once, and each side along the box.
    corners.is_some_and(|c| {
        let next = c.iter().cycle().skip(1);
        c.iter().zip(next).all(|(a, b)| (a.0 - b.0).abs() + (a.1 - b.1).abs() == 1)
    })
}

/// The bounds of a polygon of curves, as an ellipse, and whether it is one (a whole circle).
fn round(shape: &Value) -> Option<([f64; 4], bool)> {
    let ring = list(shape, "curveRings").first()?.as_array()?;
    let start = point(ring.first()?)?;
    let arcs: Vec<&Value> = ring.iter().filter_map(|p| p.get("a").or(p.get("c")).or(p.get("b"))).collect();
    if let ([arc], 2) = (arcs.as_slice(), ring.len())
        && let (Some(end), Some(center)) = (arc.get(0).and_then(point), arc.get(1).and_then(point))
        && (end[0] - start[0]).abs() + (end[1] - start[1]).abs() < 1e-6
    {
        let r = (start[0] - center[0]).hypot(start[1] - center[1]);
        // An elliptical arc gives its half axis and its shape after its centre.
        let (long, ratio) = (arc.get(5).and_then(Value::as_f64), arc.get(6).and_then(Value::as_f64));
        let turn = arc.get(4).and_then(Value::as_f64).unwrap_or(0.0);
        let (rx, ry) = match (long, ratio) {
            (Some(a), Some(k)) if a > 0.0 && k > 0.0 => {
                let upright = (turn.sin()).abs() > 0.5;
                if upright { (a * k, a) } else { (a, a * k) }
            }
            _ => (r, r),
        };
        let straight = (turn * 2.0).sin().abs() < 1e-3;
        return Some(([center[0] - rx, center[1] - ry, center[0] + rx, center[1] + ry], straight));
    }
    // Curves of other kinds: the box of their ends.
    let ends = ring.iter().filter_map(|p| point(p).or_else(|| p.as_object()?.values().next()?.get(0).and_then(point)));
    let b = ends.fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, [x, y]| {
        [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
    });
    b.iter().all(|v| v.is_finite()).then_some((b, false))
}

fn line(v: &Value, g: &Value, made: &mut Making, ctx: &mut Ctx) {
    let look = object(g, "symbol").map(|s| text::plain(s, SHAPE, ctx)).unwrap_or_default();
    let Some((color, width)) = look.stroke else { return };
    let Some(shape) = object(g, "line") else { return };
    if shape.get("curvePaths").is_some() {
        ctx.dropped(DROPPED, "a layout's curved lines".to_string());
    }
    let paths = list(shape, "paths");
    let before = made.out.layout.elements.len();
    edges(v, paths, (color, width * PT), made, ctx);
    if heads(g) != (false, false) {
        // Its arrowheads are drawn as RustGIS's, which `plain` has said.
        object(g, "symbol").iter().for_each(|s| settle(s, ctx, 0));
    }
    put_heads(g, paths, &mut made.out.layout.elements, before);
}

/// Puts the arrowheads of a line's symbol on its edges, the `elements` from `before` on.
fn put_heads(g: &Value, paths: &[Value], elements: &mut [crate::layout::Element], before: usize) {
    let (begin, end) = heads(g);
    let last = elements.len().checked_sub(1).filter(|l| *l >= before);
    let (Some(last), 1) = (last, paths.len()) else { return };
    let points: Vec<[f64; 2]> = paths.first().and_then(Value::as_array).map(|p| p.iter().filter_map(point).collect()).unwrap_or_default();
    // An edge's own start is its left end, an upright one's its top.
    let upright = |i: usize| elements.get(before + i).is_some_and(|e| matches!(e.kind, ElementKind::Line { dir: LineDir::Vertical, .. }));
    let forward = |i: usize| match (points.get(i), points.get(i + 1)) {
        (Some(a), Some(b)) if upright(i) => a[1] > b[1],
        (Some(a), Some(b)) => a[0] < b[0],
        _ => true,
    };
    let ends = [(before, forward(0), begin), (last, !forward(last - before), end)];
    for (at, own_start, on) in ends {
        if let Some(ElementKind::Line { head, .. }) = elements.get_mut(at).filter(|_| on).map(|e| &mut e.kind) {
            *head = match (*head, own_start) {
                (LineHead::None, true) => LineHead::Start,
                (LineHead::None, false) => LineHead::End,
                _ => LineHead::Both,
            };
        }
    }
}

/// Whether a line's symbol has a marker, an arrowhead, at its beginning and at its end.
fn heads(g: &Value) -> (bool, bool) {
    let layers = object(g, "symbol").and_then(|r| object(r, "symbol")).map(|s| list(s, "symbolLayers")).unwrap_or_default();
    let at = |place: &str| {
        layers
            .iter()
            .filter(|l| l.get("enable").and_then(Value::as_bool).unwrap_or(true))
            .filter_map(|l| object(l, "markerPlacement"))
            .filter(|p| kind(p) == "CIMMarkerPlacementAtExtremities")
            .any(|p| matches!(word(p, "extremityPlacement"), "" | "Both") || word(p, "extremityPlacement") == place)
    };
    (at("JustBegin"), at("JustEnd"))
}

/// Each edge of `parts` as a line element.
fn edges(v: &Value, parts: &[Value], (color, width): (crate::Rgba, f64), made: &mut Making, ctx: &mut Ctx) {
    let mut left = MAX_EDGES;
    let mut cut = 0usize;
    for part in parts {
        let points: Vec<[f64; 2]> = part.as_array().map(|p| p.iter().filter_map(point).collect()).unwrap_or_default();
        for (a, b) in points.iter().zip(points.iter().skip(1)) {
            if left == 0 {
                cut += 1;
                continue;
            }
            left -= 1;
            let (at, dir) = edge(made.units.at(*a), made.units.at(*b));
            made.add(v, at, ElementKind::Line { color, width, dir, head: LineHead::None, dash: None });
        }
    }
    if cut > 0 {
        ctx.dropped(DROPPED, format!("{cut} edges of a layout's shape past the first {MAX_EDGES}"));
    }
}

/// The box and direction of the line from `a` to `b` on the page.
fn edge([ax, ay]: [f64; 2], [bx, by]: [f64; 2]) -> (Place, LineDir) {
    // A box has a least side: a level or upright line runs down its middle.
    const THIN: f64 = crate::layout::MIN_ELEMENT_MM;
    let (x, y, w, h) = (ax.min(bx), ay.min(by), (ax - bx).abs(), (ay - by).abs());
    if h < THIN {
        ((x, y + h / 2.0 - THIN / 2.0, w, THIN), LineDir::Horizontal)
    } else if w < THIN {
        ((x + w / 2.0 - THIN / 2.0, y, THIN, h), LineDir::Vertical)
    } else {
        ((x, y, w, h), if (bx > ax) == (by > ay) { LineDir::Falling } else { LineDir::Rising })
    }
}

fn marker(v: &Value, g: &Value, made: &mut Making, ctx: &mut Ctx) {
    let Some(at) = g.get("location").and_then(point) else { return };
    let drawn = object(g, "symbol").and_then(|s| symbol::read(s, GeometryType::Point, ctx));
    ctx.approximated(APPROXIMATED, "point symbols on a layout, drawn as circles".to_string());
    let Some(d) = drawn else { return };
    let [x, y] = made.units.at(at);
    let side = f64::from(d.symbol.size).max(0.5) / PT * MM_PER_PT;
    let look = ElementKind::Ellipse { fill: d.symbol.fill, outline: d.symbol.stroke, width: f64::from(d.symbol.stroke_width), dash: None };
    made.add(v, (x - side / 2.0, y - side / 2.0, side, side), look);
}

fn picture(v: &Value, g: &Value, made: &mut Making, ctx: &mut Ctx) {
    let boxed = object(g, "box").and_then(|b| Some([num(b, "xmin")?, num(b, "ymin")?, num(b, "xmax")?, num(b, "ymax")?]));
    let Some(b) = boxed.or_else(|| object(g, "shape").and_then(bounds)) else {
        ctx.dropped(DROPPED, "a layout's picture with no box".to_string());
        return;
    };
    // The image itself, else the file's own copy of it, else the file it came from.
    let data = word(g, "pictureURL");
    let source = match data.strip_prefix("data:").and_then(|d| d.split_once(";base64,")) {
        Some((_, b64)) => format!("base64:{}", b64.trim()),
        None => [word(g, "referenceURI"), data, word(g, "sourceURL")].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_string(),
    };
    if source.is_empty() {
        ctx.dropped(LossCode::DroppedArcgisElement, "a layout's picture with no image".to_string());
        return;
    }
    let degrees = turn(v);
    let at = turned(v, place(b, made.units), degrees, made.units);
    let Some(element) = made.add(v, at, ElementKind::picture(String::new(), None)) else { return };
    if let Some(e) = made.out.layout.element_mut(element) {
        e.set_rotation(degrees);
    }
    dress(Some(element), object(g, "frame"), made, ctx);
    made.out.pictures.push(LayoutPicture { element, source, notes: Vec::new() });
}

#[cfg(test)]
mod tests {
    use super::super::tests::{layout, ring};
    use super::*;
    use serde_json::json;

    /// The heads of the edges of the line graphic `g`.
    fn with_heads(g: &Value) -> Vec<LineHead> {
        let paths = g["line"]["paths"].as_array().unwrap();
        let mut l = crate::layout::Layout::new("L", 100.0, 100.0);
        for _ in 1..paths[0].as_array().unwrap().len() {
            let kind = ElementKind::Line { color: CLEAR, width: 1.0, dir: LineDir::Falling, head: LineHead::None, dash: None };
            l.add("E", (0.0, 0.0, 9.0, 9.0), kind);
        }
        put_heads(g, paths, &mut l.elements, 0);
        l.elements.iter().map(|e| if let ElementKind::Line { head, .. } = &e.kind { *head } else { LineHead::None }).collect()
    }

    fn element(graphic: Value) -> Value {
        json!({"type": "CIMGraphicElement", "name": "G", "visible": true, "graphic": graphic})
    }

    fn font(across: &str, down: &str) -> Value {
        json!({"type": "CIMSymbolReference", "symbol": {"type": "CIMTextSymbol", "fontFamilyName": "Tahoma", "fontStyleName": "Bold",
            "height": 72, "horizontalAlignment": across, "verticalAlignment": down}})
    }

    #[test]
    fn a_text_at_a_point_sits_on_it() {
        for (across, down, x, y) in [("Left", "Bottom", 0.0, 1.0), ("Right", "Top", 1.0, 0.0), ("Center", "Center", 0.5, 0.5)] {
            let (l, notes) = layout(json!([element(
                json!({"type": "CIMTextGraphic", "text": "A {b}", "symbol": font(across, down), "shape": {"x": 2, "y": 3}})
            )]));
            assert_eq!(notes, 0);
            let e = &l.layout.elements[0];
            assert!((e.x + x * e.w - 50.8).abs() < 1e-9 && (e.y + y * e.h - 5.5 * 25.4).abs() < 1e-9, "{across} {down}");
            assert!(matches!(&e.kind, ElementKind::Text { text, bold: true, wrap: false, .. } if text == "A (b)"));
        }
    }

    #[test]
    fn a_turned_text_keeps_its_point() {
        let mut v = element(json!({"type": "CIMTextGraphic", "text": "A", "symbol": font("Left", "Bottom"), "shape": {"x": 2, "y": 3}}));
        v["rotation"] = json!(90);
        let (l, _) = layout(json!([v]));
        let e = &l.layout.elements[0];
        assert!(matches!(e.kind, ElementKind::Text { rotation, .. } if rotation == -90.0));
        // Turned back about its box's centre, its bottom-left corner, now right and down of the centre, is on the point.
        let (cx, cy) = (e.x + e.w / 2.0, e.y + e.h / 2.0);
        assert!((cx + e.h / 2.0 - 50.8).abs() < 1e-6 && (cy + e.w / 2.0 - 5.5 * 25.4).abs() < 1e-6, "{cx} {cy}");
    }

    #[test]
    fn a_paragraph_wraps_in_its_box() {
        let g = json!({"type": "CIMParagraphTextGraphic", "text": "Some words", "symbol": font("Center", "Top"), "shape": ring(1.0, 1.0, 5.0, 4.0)});
        let (l, notes) = layout(json!([element(g)]));
        let e = &l.layout.elements[0];
        assert_eq!(notes, 0);
        assert!((e.w - 101.6).abs() < 1e-9 && matches!(e.kind, ElementKind::Text { wrap: true, .. }));
    }

    #[test]
    fn boxes_circles_and_other_shapes() {
        let shape = |polygon: Value| element(json!({"type": "CIMPolygonGraphic", "polygon": polygon}));
        let (l, notes) = layout(json!([shape(ring(1.0, 1.0, 2.0, 3.0))]));
        assert!(matches!(l.layout.elements[0].kind, ElementKind::Rectangle { .. }) && notes == 0);
        let circle = json!({"curveRings": [[[3, 2], {"a": [[3, 2], [2, 2], 0, 1]}]]});
        let (l, notes) = layout(json!([shape(circle)]));
        let e = &l.layout.elements[0];
        assert!(matches!(e.kind, ElementKind::Ellipse { .. }) && (e.w - 50.8).abs() < 1e-9 && notes == 0);
        assert!(!is_box(&json!([[0, 0], [1, 1], [0, 1], [1, 0], [0, 0]]), [0.0, 0.0, 1.0, 1.0]));
        assert!(is_box(&json!([[0, 0], [0, 1], [1, 1], [1, 0]]), [0.0, 0.0, 1.0, 1.0]));
    }

    #[test]
    fn edges_run_their_way() {
        assert_eq!(edge([0.0, 0.0], [10.0, 5.0]), ((0.0, 0.0, 10.0, 5.0), LineDir::Falling));
        assert_eq!(edge([10.0, 0.0], [0.0, 5.0]).1, LineDir::Rising);
        assert_eq!(edge([0.0, 5.0], [10.0, 5.0]).1, LineDir::Horizontal);
        assert_eq!(edge([5.0, 0.0], [5.0, 9.0]).1, LineDir::Vertical);
    }

    #[test]
    fn a_line_keeps_its_arrowheads() {
        let line = |placed: &str, path: Value| {
            let g = json!({"line": {"paths": [path]}, "symbol": {"symbol": {"symbolLayers": [
                {"markerPlacement": {"type": "CIMMarkerPlacementAtExtremities", "extremityPlacement": placed}}]}}});
            with_heads(&g)
        };
        assert_eq!(line("Both", json!([[0, 0], [1, 1]])), vec![LineHead::Both]);
        assert_eq!(line("JustEnd", json!([[0, 0], [1, 1]])), vec![LineHead::End]);
        assert_eq!(line("JustEnd", json!([[1, 1], [0, 0]])), vec![LineHead::Start]);
        assert_eq!(line("Both", json!([[0, 0], [1, 1], [2, 0]])), vec![LineHead::Start, LineHead::End]);
        assert_eq!(line("Other", json!([[0, 0], [1, 1]])), vec![LineHead::None]);
    }

    #[test]
    fn a_picture_keeps_its_data_first() {
        let picture = |more: Value| {
            let mut g = json!({"type": "CIMPictureGraphic", "box": {"xmin": 1, "ymin": 1, "xmax": 2, "ymax": 2}});
            g.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            layout(json!([element(g)]))
        };
        let (l, notes) = picture(json!({"pictureURL": "data:image/png;base64,AAAA", "sourceURL": "C:\\a.png"}));
        assert_eq!((l.pictures[0].source.as_str(), notes), ("base64:AAAA", 0));
        assert_eq!(
            picture(json!({"referenceURI": "CIMPATH=Pictures/a.png", "sourceURL": "C:\\a.png"})).0.pictures[0].source,
            "CIMPATH=Pictures/a.png"
        );
        assert_eq!(picture(json!({})).1, 1);
    }

    #[test]
    fn dynamic_text_that_isnt_carried_is_said() {
        let g = json!({"type": "CIMTextGraphic", "text": "<dyn type=\"project\" property=\"path\"/>", "shape": {"x": 1, "y": 1}});
        assert_eq!(layout(json!([element(g)])).1, 1);
        let kept = json!({"type": "PropertySet", "propertySetItems": ["IsCached", true, "ParsedText", "Sheet {3}"]});
        let g =
            json!({"type": "CIMTextGraphic", "text": "<dyn type=\"table\" field=\"a\"/>", "shape": {"x": 1, "y": 1}, "attributes": kept});
        let (l, notes) = layout(json!([element(g)]));
        assert!(matches!(&l.layout.elements[0].kind, ElementKind::Text { text, .. } if text == "Sheet (3)") && notes == 1);
    }
}
