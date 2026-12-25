//! A `CIMLayout`: its page, and its elements bottom to top, as ArcGIS lists them.
//!
//! ArcGIS places things from the page's bottom-left corner, up, in the page's units; RustGIS from
//! the top-left, down, in millimetres. Line widths and gaps are in points (1/72 inch).

mod dynamic;
mod graphic;
mod grid;
mod surround;

use serde_json::Value;

use super::labels::text::{self, Says, flag, list, num, object, word};
use super::{Ctx, PT, kind};
use crate::Rgba;
use crate::layout::{
    Background, Element, ElementKind, FIT_MARGIN, INDICATOR_COLOR, INDICATOR_WIDTH, Layout, MAX_BACKGROUND_PADDING, MAX_BACKGROUND_RADIUS,
    MAX_BACKGROUND_WIDTH, MAX_GUIDES, SHADOW_OFFSET_MM, Shadow,
};
use crate::qgis::{FrameView, LayoutFrame, LayoutSeries, ProjectLayout};
use rustgis_data::loss::LossCode;

const APPROXIMATED: LossCode = LossCode::ApproximatedArcgisElement;
const DROPPED: LossCode = LossCode::DroppedArcgisElement;
const FRAME: Says = Says { what: "layout frames", approximated: APPROXIMATED, dropped: DROPPED };

/// The most elements of a layout read; a RustGIS layout keeps 500.
const MAX_ELEMENTS: usize = 500;
/// The deepest groups are read.
const MAX_GROUPS: usize = 16;
/// Millimetres in a point.
const MM_PER_PT: f64 = 25.4 / 72.0;

const CLEAR: Rgba = Rgba::new(0, 0, 0, 0);

/// The page's units and height.
#[derive(Clone, Copy, Debug)]
struct Units {
    /// Millimetres in one.
    mm: f64,
    /// The page's height, in millimetres.
    height: f64,
}

impl Units {
    /// A place on the page as RustGIS counts it.
    fn at(self, [x, y]: [f64; 2]) -> [f64; 2] {
        [x * self.mm, self.height - y * self.mm]
    }
}

/// A box on the page (left, top, width, height), in millimetres.
type Place = (f64, f64, f64, f64);

/// The layout being made, and what waits for every element to be read.
struct Making {
    out: ProjectLayout,
    units: Units,
    /// The field naming the pages of its map series.
    page_name: Option<String>,
    /// Its map frames by name.
    frames: Vec<(String, u32)>,
    /// The elements that show a map frame, by its name.
    links: Vec<(u32, String)>,
    grouped: bool,
    cut: usize,
}

impl Making {
    /// Adds an element of ArcGIS's `v`, unless the layout is full.
    fn add(&mut self, v: &Value, place: Place, element: ElementKind) -> Option<u32> {
        if self.out.layout.elements.len() >= MAX_ELEMENTS {
            self.cut += 1;
            return None;
        }
        let name = word(v, "name").trim();
        let name: String = if name.is_empty() { element.label() } else { name }.chars().take(100).collect();
        let id = self.out.layout.add(name, place, element);
        if let Some(e) = self.out.layout.element_mut(id) {
            e.visible = flag(v, "visible");
            e.locked = flag(v, "locked");
        }
        Some(id)
    }
}

/// Reads a layout; `None` for one with no page.
pub(super) fn read(layout: &Value, ctx: &mut Ctx) -> Option<ProjectLayout> {
    if kind(layout) != "CIMLayout" {
        return None;
    }
    ctx.seen(layout);
    let page = object(layout, "page").filter(|p| kind(p) == "CIMPage")?;
    ctx.seen(page);
    let mm = unit_mm(page.get("units")).unwrap_or_else(|| {
        ctx.approximated(APPROXIMATED, "a layout page in units that aren't read, taken as inches".to_string());
        25.4
    });
    let side = |key: &str| num(page, key).map(|v| v * mm).filter(|v| *v > 0.0);
    let (width, height) = (side("width")?, side("height")?);
    let units = Units { mm, height };
    let mut made = Making {
        out: ProjectLayout {
            layout: Layout::new(word(layout, "name").trim(), width, height),
            frames: Vec::new(),
            pictures: Vec::new(),
            tables: Vec::new(),
            series: None,
            legends: Vec::new(),
        },
        units,
        page_name: None,
        frames: Vec::new(),
        links: Vec::new(),
        grouped: false,
        cut: 0,
    };
    guides(page, &mut made, ctx);
    // How it was printed and when it was saved draw nothing.
    for v in [page.get("printerPreferences"), layout.get("dateExported"), layout.get("datePrinted"), layout.get("sourceModifiedTime")]
        .into_iter()
        .flatten()
    {
        settle(v, ctx, 0);
    }
    let series = object(layout, "mapSeries").filter(|s| flag(s, "enabled"));
    made.page_name = series.map(|s| word(s, "nameField").trim().to_string()).filter(|n| !n.is_empty());
    elements(list(layout, "elements"), &mut made, ctx, (true, 0));
    link(&mut made, ctx);
    if let Some(s) = series {
        map_series(s, &mut made, ctx);
    }
    if made.grouped {
        ctx.approximated(APPROXIMATED, "the groups of a layout's elements, each element on its own".to_string());
    }
    if made.cut > 0 {
        ctx.dropped(DROPPED, format!("{} elements of a layout past the first {MAX_ELEMENTS}", made.cut));
    }
    Some(made.out)
}

/// A linear unit's length in millimetres, by its code.
fn unit_mm(units: Option<&Value>) -> Option<f64> {
    Some(match unit_code(units?)? {
        9001 => 1000.0,
        9002 => 304.8,
        9003 => 1200.0 / 3937.0 * 1000.0,
        1025 | 109_007 => 1.0,
        1033 | 109_006 => 10.0,
        109_008 => 25.4,
        109_009 => 100.0 / 3937.0 * 1000.0,
        109_016 => MM_PER_PT,
        _ => return None,
    })
}

/// A unit's code: a number, or an object naming it as JSON (`uwkid`) or XML (`WKID`) does.
fn unit_code(units: &Value) -> Option<i64> {
    let named = |o: &serde_json::Map<String, Value>| {
        let key = |k: &str| k.eq_ignore_ascii_case("uwkid") || k.eq_ignore_ascii_case("wkid");
        o.iter().find(|(k, _)| key(k)).and_then(|(_, v)| v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()))
    };
    units.as_f64().or_else(|| named(units.as_object()?)).map(|code| code as i64)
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

fn guides(page: &Value, made: &mut Making, ctx: &mut Ctx) {
    let mut cut = 0;
    for g in list(page, "guides").iter().filter(|g| kind(g) == "CIMGuide") {
        ctx.seen(g);
        let Some(at) = num(g, "position") else { continue };
        let (list, at) = if word(g, "orientation") == "Vertical" {
            (&mut made.out.layout.guides.x, at * made.units.mm)
        } else {
            (&mut made.out.layout.guides.y, made.units.height - at * made.units.mm)
        };
        if list.len() < MAX_GUIDES { list.push(at) } else { cut += 1 }
    }
    if cut > 0 {
        ctx.dropped(DROPPED, format!("{cut} of a layout page's guides past the {MAX_GUIDES} a page keeps"));
    }
}

fn elements(all: &[Value], made: &mut Making, ctx: &mut Ctx, (shown, depth): (bool, usize)) {
    for v in all {
        let before = made.out.layout.elements.len();
        match kind(v) {
            "CIMGroupElement" => {
                ctx.seen(v);
                if depth >= MAX_GROUPS {
                    ctx.dropped(DROPPED, "elements in groups nested too deep".to_string());
                    continue;
                }
                made.grouped = true;
                elements(list(v, "elements"), made, ctx, (shown && flag(v, "visible"), depth + 1));
                continue;
            }
            "CIMMapFrame" => map_frame(v, made, ctx),
            "CIMGraphicElement" => graphic::read(v, made, ctx),
            _ => surround::read(v, made, ctx),
        }
        for p in list(v, "customProperties").iter().filter(|p| kind(p) == "CIMStringMap") {
            ctx.seen(p);
        }
        if !shown {
            made.out.layout.elements.iter_mut().skip(before).for_each(|e| e.visible = false);
        }
    }
}

/// The bounds of a polygon's first ring (`rings` or `curveRings`), in the page's units.
fn bounds(polygon: &Value) -> Option<[f64; 4]> {
    let ring = list(polygon, "rings").first().or(list(polygon, "curveRings").first())?.as_array()?;
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for [x, y] in ring.iter().filter_map(point) {
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    (b.iter().all(|v| v.is_finite())).then_some(b)
}

/// A point written `[x, y]` or `{"x": …, "y": …}`.
fn point(v: &Value) -> Option<[f64; 2]> {
    let at = |i: usize, key: &str| v.get(i).or(v.get(key)).and_then(Value::as_f64).filter(|n| n.is_finite());
    Some([at(0, "x")?, at(1, "y")?])
}

/// The box `b` (in the page's units) covers of the page.
fn place(b: [f64; 4], units: Units) -> Place {
    let [x, y] = units.at([b[0], b[3]]);
    (x, y, (b[2] - b[0]) * units.mm, (b[3] - b[1]) * units.mm)
}

/// The box of an element's `frame`.
fn frame_place(v: &Value, units: Units) -> Option<Place> {
    Some(place(bounds(object(v, "frame")?)?, units))
}

/// How far an element is turned, in degrees clockwise.
fn turn(v: &Value) -> f64 {
    crate::layout::rotation(0.0 - num(v, "rotation").unwrap_or(0.0))
}

/// `place` moved to where turning the element `degrees` clockwise about its rotation centre puts
/// it (RustGIS turns it about its own).
fn turned(v: &Value, (x, y, w, h): Place, degrees: f64, units: Units) -> Place {
    let Some(about) = v.get("rotationCenter").and_then(point).filter(|_| degrees != 0.0) else { return (x, y, w, h) };
    let [ax, ay] = units.at(about);
    let (dx, dy) = (x + w / 2.0 - ax, y + h / 2.0 - ay);
    let (s, c) = degrees.to_radians().sin_cos();
    (ax + dx * c - dy * s - w / 2.0, ay + dx * s + dy * c - h / 2.0, w, h)
}

/// Gives an element the border, background and shadow of its graphic frame.
fn dress(id: Option<u32>, frame: Option<&Value>, made: &mut Making, ctx: &mut Ctx) {
    let Some(frame) = frame.filter(|f| kind(f) == "CIMGraphicFrame") else { return };
    ctx.seen(frame);
    let look = |key: &str, ctx: &mut Ctx| object(frame, key).map(|s| text::plain(s, FRAME, ctx)).unwrap_or_default();
    let (border, back, shadow) = (look("borderSymbol", ctx), look("backgroundSymbol", ctx), look("shadowSymbol", ctx));
    let gap = |a: &str, b: &str| (num(frame, a).unwrap_or(0.0) + num(frame, b).unwrap_or(0.0)) / 2.0 * MM_PER_PT;
    let radius = num(frame, "borderCornerRounding").or(num(frame, "backgroundCornerRounding")).unwrap_or(0.0).max(0.0);
    let Some(e) = id.and_then(|id| made.out.layout.element_mut(id)) else { return };
    let (color, width) = border.stroke.or(back.stroke).unwrap_or((CLEAR, 0.0));
    let width = (width * PT).min(MAX_BACKGROUND_WIDTH);
    let fill = back.fill.or(border.fill);
    let mut whole = true;
    if let ElementKind::MapFrame { border_color, border_width, .. } = &mut e.kind {
        (*border_color, *border_width) = (color, width);
        whole = fill.is_none_or(|f| f == Rgba::rgb(255, 255, 255));
    } else if fill.is_some() || width > 0.0 {
        let padding = if width > 0.0 { gap("borderGapX", "borderGapY") } else { gap("backgroundGapX", "backgroundGapY") };
        // The rounding is a share of half the shorter side.
        let radius = radius.min(100.0) / 100.0 * e.w.min(e.h) / 2.0;
        e.background = Some(Background {
            fill: fill.unwrap_or(CLEAR),
            outline: color,
            width,
            radius: radius.min(MAX_BACKGROUND_RADIUS),
            padding: padding.clamp(0.0, MAX_BACKGROUND_PADDING),
        });
    }
    if let Some(c) = shadow.fill {
        whole &= cast(e, c, [num(frame, "shadowOffsetX").unwrap_or(0.0), num(frame, "shadowOffsetY").unwrap_or(0.0)]);
    }
    if !whole {
        ctx.dropped(DROPPED, "backgrounds or shadows of layout elements RustGIS draws without".to_string());
    }
}

/// Gives `e` a sharp shadow moved `offset` points right and up; whether it takes one.
fn cast(e: &mut Element, color: Rgba, offset: [f64; 2]) -> bool {
    let mm = |v: f64| (v * MM_PER_PT).clamp(-SHADOW_OFFSET_MM, SHADOW_OFFSET_MM);
    let opacity = f64::from(color.a()) / 255.0;
    e.shadow =
        Some(Shadow { dx: mm(offset[0]), dy: mm(-offset[1]), blur: 0.0, color: Rgba::rgb(color.r(), color.g(), color.b()), opacity });
    if !e.casts_shadow() {
        e.shadow = None;
    }
    e.shadow.is_some()
}

fn map_frame(v: &Value, made: &mut Making, ctx: &mut Ctx) {
    ctx.seen(v);
    let Some(at) = frame_place(v, made.units) else {
        ctx.dropped(DROPPED, "a map frame with no box".to_string());
        return;
    };
    if turn(v) != 0.0 {
        ctx.approximated(APPROXIMATED, "turned map frames, drawn upright".to_string());
    }
    let view = object(v, "view").filter(|m| kind(m) == "CIMMapView");
    let camera = view.and_then(|m| object(m, "camera")).filter(|c| kind(c) == "CIMViewCamera");
    if let Some(m) = view {
        ctx.seen(m);
        if !matches!(word(m, "viewingMode"), "" | "Map") {
            ctx.dropped(LossCode::DroppedArcgis3d, "a layout's scene, shown as a flat map".to_string());
        }
    }
    if let Some(c) = camera {
        ctx.seen(c);
    }
    // Settings of a view with no time and no floors shown; others are for the closing walk.
    let idle = |k: &&str, c: &Value| match *k {
        "timeDisplay" => {
            c.as_object().is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "type" | "defaultTimeIntervalUnits" | "timeRelation")))
        }
        _ => {
            c.as_object().is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "type" | "longNames" | "enabled" | "floorVisibilityMode")))
        }
    };
    for k in ["timeDisplay", "floorFilterSettings"] {
        if let Some(c) = view.and_then(|m| object(m, k)).filter(|c| idle(&k, c)) {
            settle(c, ctx, 0);
        }
    }
    if let Some(a) = object(v, "autoCamera").filter(|a| kind(a) == "CIMAutoCamera") {
        settle(a, ctx, 0);
        if word(a, "source") == "MapFrameLink" {
            ctx.dropped(DROPPED, "a map frame that follows another's view, kept at the view it had".to_string());
        }
    }
    let scale = camera.and_then(|c| num(c, "scale")).filter(|s| *s > 0.0);
    // A side the file leaves out is at 0; with neither, the camera was never set.
    let side = |key: &str| camera.and_then(|c| num(c, key));
    let center = match (side("x"), side("y")) {
        (None, None) => None,
        (x, y) => Some([x.unwrap_or(0.0), y.unwrap_or(0.0)]),
    };
    let center = center.filter(|_| scale.is_some());
    let uri = [word(v, "uRI"), word(v, "URI"), view.map(|m| word(m, "viewableObjectPath")).unwrap_or_default()];
    let map = uri.into_iter().find(|u| !u.is_empty()).unwrap_or_default().to_string();
    let mut grids = grid::read(v, scale.unwrap_or(0.0), at.2, made.units, ctx).into_iter();
    let element = ElementKind::MapFrame {
        map: String::new(),
        center: rustgis_geom::Coord::new(0.0, 0.0),
        scale: 1.0,
        shape: Default::default(),
        grid: grids.next(),
        grids: grids.collect(),
        sections: Vec::new(),
        extent_of: None,
        extent_color: INDICATOR_COLOR,
        extent_width: INDICATOR_WIDTH,
        extent_fill: None,
        more_extents: Vec::new(),
        extent_numbers: false,
        hide_graticule: false,
        border_color: CLEAR,
        border_width: 0.0,
        // A camera's heading counts anticlockwise.
        bearing: crate::layout::rotation(-camera.and_then(|c| num(c, "heading")).unwrap_or(0.0)),
        pitch: 0.0,
    };
    let Some(id) = made.add(v, at, element) else { return };
    made.frames.push((word(v, "name").to_string(), id));
    dress(Some(id), object(v, "graphicFrame"), made, ctx);
    let view = FrameView { map, center, scale: scale.unwrap_or(1.0) };
    made.out.frames.push(LayoutFrame { element: id, extent: [0.0; 4], crs: None, view: Some(view) });
    let shown = |i: &&Value| kind(i) == "CIMExtentIndicator" && flag(i, "isVisible");
    for i in list(v, "extentIndicators").iter().filter(shown).take(20) {
        ctx.seen(i);
        if !matches!(word(i, "extentIndicatorType"), "" | "Frame") {
            ctx.approximated(APPROXIMATED, "extent indicators in a shape of their own, drawn as the frame's outline".to_string());
        }
        if !matches!(word(i, "leaderType"), "" | "None") {
            ctx.dropped(DROPPED, "leader lines of extent indicators".to_string());
        }
        let p = object(i, "symbol").map(|s| text::plain(s, FRAME, ctx)).unwrap_or_default();
        made.links.push((id, word(i, "sourceMapFrame").to_string()));
        if let Some(ElementKind::MapFrame { extent_color, extent_width, extent_fill, .. }) =
            made.out.layout.element_mut(id).map(|e| &mut e.kind)
        {
            if let Some((color, width)) = p.stroke {
                (*extent_color, *extent_width) = (color, width * PT);
            }
            *extent_fill = p.fill;
        }
    }
    if !list(v, "layerVisibilityOverrides").is_empty() && flag(v, "overrideLayerVisibility") {
        ctx.dropped(DROPPED, "a map frame's own choice of visible layers".to_string());
    }
}

/// Points each surround at the map frame it names, or the layout's first.
fn link(made: &mut Making, ctx: &mut Ctx) {
    let first = made.out.layout.first_frame();
    let turns: Vec<(u32, f64)> = made
        .out
        .layout
        .elements
        .iter()
        .filter_map(|e| match e.kind {
            ElementKind::MapFrame { bearing, .. } => Some((e.id, bearing)),
            _ => None,
        })
        .collect();
    for (id, name) in std::mem::take(&mut made.links) {
        let named = made.frames.iter().find(|(n, _)| *n == name).map(|(_, f)| *f);
        let Some(e) = made.out.layout.element_mut(id) else { continue };
        let of = match &mut e.kind {
            ElementKind::MapFrame { extent_of, .. } => {
                // An overview of a frame that isn't there shows nothing.
                *extent_of = named.filter(|f| *f != id);
                continue;
            }
            ElementKind::ScaleBar { frame, .. }
            | ElementKind::NorthArrow { frame, .. }
            | ElementKind::Legend { frame, .. }
            | ElementKind::Table { frame, .. } => frame,
            _ => continue,
        };
        if let Some(f) = named.or(first) {
            *of = f;
            // An arrow is turned with its frame, which the turn the file gives counts already.
            if let (ElementKind::NorthArrow { .. }, Some((_, bearing))) = (&e.kind, turns.iter().find(|(id, _)| *id == f)) {
                e.set_rotation(crate::layout::rotation(e.rotation + bearing));
            }
        } else {
            made.out.layout.remove(id);
            made.out.legends.retain(|l| l.element != id);
            made.out.tables.retain(|t| t.element != id);
            ctx.dropped(DROPPED, "legends, scale bars, north arrows and tables of a layout with no map frame".to_string());
        }
    }
}

fn map_series(s: &Value, made: &mut Making, ctx: &mut Ctx) {
    if kind(s) != "CIMSpatialMapSeries" {
        return;
    }
    ctx.seen(s);
    let named = made.frames.iter().find(|(n, _)| n == word(s, "mapFrameName")).map(|(_, f)| *f);
    let Some(frame) = named.or(made.out.layout.first_frame()) else {
        ctx.dropped(DROPPED, "a map series with no map frame".to_string());
        return;
    };
    // RustGIS's fit leaves a little room of its own.
    let own = |more: f64| ((more / FIT_MARGIN - 1.0) / 2.0).clamp(0.0, 5.0);
    let keep_scale = word(s, "extentOptions") == "ExtentCenter";
    let margin = match word(s, "marginType") {
        _ if keep_scale => 0.0,
        "Percent" | "" => own(1.0 + num(s, "margin").unwrap_or(0.0) / 100.0),
        _ => {
            ctx.approximated(APPROXIMATED, "a map series' margin given in units, drawn as a tenth of each feature".to_string());
            own(1.1)
        }
    };
    if word(s, "extentOptions") == "DataDriven" {
        ctx.approximated(APPROXIMATED, "a map series whose scales are in a field, fitted to each feature".to_string());
    }
    if ["rotationField", "spatialReferenceField", "scaleField"].iter().any(|k| !word(s, k).is_empty()) || flag(s, "clipMapToIndexFeature") {
        ctx.dropped(DROPPED, "a map series' rotation, scale or coordinate system fields, or its clip to each feature".to_string());
    }
    if !word(s, "sortField").is_empty() && word(s, "sortField") != word(s, "nameField") {
        ctx.approximated(APPROXIMATED, "a map series sorted by a field of its own, in its layer's order".to_string());
    }
    made.out.series = Some(LayoutSeries {
        frame,
        layer: usize::MAX,
        uri: Some(word(s, "indexLayerURI").to_string()),
        name: made.page_name.clone().unwrap_or_default(),
        margin,
        keep_scale,
        first: true,
    });
}

#[cfg(test)]
mod tests {
    use super::super::labels::tests::with_ctx;
    use super::*;
    use serde_json::json;

    /// `rings` of a box.
    pub(super) fn ring(x0: f64, y0: f64, x1: f64, y1: f64) -> Value {
        json!({"rings": [[[x0, y0], [x0, y1], [x1, y1], [x1, y0], [x0, y0]]]})
    }

    pub(super) fn layout(elements: Value) -> (ProjectLayout, usize) {
        let v = json!({"type": "CIMLayout", "name": "Sheet", "elements": elements,
            "page": {"type": "CIMPage", "width": 11, "height": 8.5, "units": {"uwkid": 109008}}});
        with_ctx(|ctx| read(&v, ctx).unwrap())
    }

    pub(super) fn frame(name: &str) -> Value {
        json!({"type": "CIMMapFrame", "name": name, "visible": true, "frame": ring(1.0, 1.0, 11.0, 8.5), "uRI": "CIMPATH=map/map.json",
            "view": {"type": "CIMMapView", "viewingMode": "Map", "camera": {"type": "CIMViewCamera", "x": 5, "y": 6, "scale": 1000, "heading": 15}}})
    }

    #[test]
    fn a_map_frame_keeps_its_box_and_view() {
        let (l, notes) = layout(json!([frame("Main")]));
        assert_eq!(notes, 0);
        let e = &l.layout.elements[0];
        assert!((e.x - 25.4).abs() < 1e-9 && e.y.abs() < 1e-9 && (e.w - 254.0).abs() < 1e-9 && (e.h - 190.5).abs() < 1e-9);
        assert!(matches!(e.kind, ElementKind::MapFrame { bearing, border_width, .. } if bearing == -15.0 && border_width == 0.0));
        let view = l.frames[0].view.clone().unwrap();
        assert_eq!((view.map.as_str(), view.center, view.scale), ("CIMPATH=map/map.json", Some([5.0, 6.0]), 1000.0));
        assert_eq!(view.extent(1.0, (e.w, e.h)), Some([5.0 - 127.0, 6.0 - 95.25, 5.0 + 127.0, 6.0 + 95.25]));
    }

    #[test]
    fn groups_are_opened_and_said() {
        let group = json!({"type": "CIMGroupElement", "visible": false, "elements": [frame("A"), frame("B")]});
        let (l, notes) = layout(json!([group]));
        assert_eq!((l.layout.elements.len(), l.layout.elements.iter().any(|e| e.visible), notes), (2, false, 1));
        let mut deep = json!([frame("A")]);
        for _ in 0..40 {
            deep = json!([{"type": "CIMGroupElement", "visible": true, "elements": deep}]);
        }
        assert_eq!(layout(deep).0.layout.elements.len(), 0);
    }

    #[test]
    fn an_overview_names_its_frame() {
        let mut over = frame("Over");
        over["extentIndicators"] = json!([{"type": "CIMExtentIndicator", "isVisible": true, "sourceMapFrame": "Main"}]);
        let (l, _) = layout(json!([over, frame("Main")]));
        let main = l.layout.elements[1].id;
        assert!(matches!(l.layout.elements[0].kind, ElementKind::MapFrame { extent_of, .. } if extent_of == Some(main)));
    }

    #[test]
    fn a_turned_box_goes_about_its_rotation_centre() {
        let units = Units { mm: 1.0, height: 100.0 };
        let v = json!({"rotation": 90, "rotationCenter": {"x": 0, "y": 0}});
        // A quarter turn anticlockwise about the page's bottom-left corner takes the box's centre
        // from (20, 5) to (-5, 20), counted up the page.
        let (x, y, w, h) = turned(&v, place([10.0, 0.0, 30.0, 10.0], units), turn(&v), units);
        assert!((x + w / 2.0 + 5.0).abs() < 1e-9 && (y + h / 2.0 - 80.0).abs() < 1e-9, "{x} {y}");
    }

    #[test]
    fn a_map_series_names_its_layer() {
        let v = json!({"type": "CIMLayout", "name": "S", "elements": [frame("Main")],
            "page": {"type": "CIMPage", "width": 210, "height": 297, "units": {"uwkid": 1025}, "guides": [
                {"type": "CIMGuide", "position": 10, "orientation": "Vertical"}, {"type": "CIMGuide", "position": 10, "orientation": "Horizontal"}]},
            "mapSeries": {"type": "CIMSpatialMapSeries", "enabled": true, "mapFrameName": "Main", "indexLayerURI": "CIMPATH=a/b.json",
                "nameField": "Sheet", "sortField": "Sheet", "extentOptions": "BestFit", "marginType": "Percent", "margin": 32}});
        let (mut l, notes) = with_ctx(|ctx| read(&v, ctx).unwrap());
        assert_eq!((notes, l.layout.guides.x.clone(), l.layout.guides.y.clone()), (0, vec![10.0], vec![287.0]));
        l.find_layers(|uri| (uri == "CIMPATH=a/b.json").then_some(3));
        let s = l.series.unwrap();
        assert_eq!((s.layer, s.name.as_str(), (s.margin * 1e9).round() / 1e9, s.keep_scale), (3, "Sheet", 0.1, false));
    }

    #[test]
    fn junk_is_no_layout() {
        for v in [json!(null), json!({"type": "CIMLayout"}), json!({"type": "CIMLayout", "page": {"type": "CIMPage", "width": "x"}})] {
            assert!(with_ctx(|ctx| read(&v, ctx).is_none()).0);
        }
        layout(json!([3, null, {"type": "CIMMapFrame"}, {"type": "CIMGraphicElement"}, {"type": "CIMLegend"}, {"type": "CIMScaleLine"}]));
    }
}
