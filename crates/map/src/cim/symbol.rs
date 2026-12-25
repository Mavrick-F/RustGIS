//! `CIMPointSymbol`, `CIMLineSymbol`, `CIMPolygonSymbol` and their symbol layers, effects and
//! marker placements, as RustGIS's symbol with its stacked strokes and fills.
//!
//! Symbol layers are listed top first; RustGIS stacks them bottom first. An offset effect's
//! positive distance is to the left of a line and out of a polygon, RustGIS's to the right and
//! into it.

mod colour;
mod glyph;
mod image;
mod marker;
mod shape;
mod value;

use std::collections::BTreeMap;

use serde_json::Value;

use super::{Ctx, PT, kind};
use crate::Rgba;
use crate::fills::{FillLayer, FillPattern, GradientPoint, GradientShape, Scatter, Spread, Stop, Stops};
use crate::symbology::{
    Dash, DashEnds, LineCap, LineFit, LineJoin, LineMark, LineMarkers, LineStroke, MAX_MARKER_SIZE, MAX_STROKE_WIDTH, Marker, MarkerEnds,
    Placements, Symbol,
};
pub use glyph::{FindGlyph, FontGlyph, Seg};
use marker::{Mark, points};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;

pub(super) use colour::{colour, ramp};
pub(super) use value::{flag, get, list, num, num_or, number, numbers, text, word};

/// A CIM symbol as RustGIS draws it. Strokes and fills are bottom first and empty when `symbol`
/// alone draws the same.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Drawn {
    pub symbol: Symbol,
    pub strokes: Vec<LineStroke>,
    pub fills: Vec<FillLayer>,
}

impl Drawn {
    /// Nothing drawn.
    pub fn hidden() -> Drawn {
        let none = Rgba::TRANSPARENT;
        let symbol = Symbol { fill: none, stroke: none, stroke_width: 0.0, size: 0.0, marker: Marker::Circle };
        Drawn { symbol, strokes: Vec::new(), fills: Vec::new() }
    }

    /// Whether it draws anything.
    pub fn draws(&self, geometry: GeometryType) -> bool {
        !self.strokes.is_empty() || !self.fills.is_empty() || self.symbol.draws(geometry)
    }
}

/// The level each named symbol layer draws at, where a renderer draws symbol layers in its own
/// order (`symbolLayerDrawing`), 0 the lowest.
pub(super) type Levels = BTreeMap<String, u8>;

const SYMBOL: LossCode = LossCode::ApproximatedArcgisSymbol;
/// The most symbol layers read of one symbol.
const MAX_LAYERS: usize = 256;

/// Reads a symbol, or a `CIMSymbolReference` around one, for features of `geometry`.
pub(super) fn read(v: &Value, geometry: GeometryType, ctx: &mut Ctx) -> Option<Drawn> {
    read_at(v, geometry, None, ctx)
}

/// [`read`], each layer at its level.
pub(super) fn read_at(v: &Value, geometry: GeometryType, levels: Option<&Levels>, ctx: &mut Ctx) -> Option<Drawn> {
    if kind(v) == "CIMSymbolReference" {
        ctx.seen(v);
        varied(v, ctx);
        return read_at(get(v, "symbol").filter(|s| kind(s) != "CIMSymbolReference")?, geometry, levels, ctx);
    }
    if get(v, "useRealWorldSymbolSizes").and_then(Value::as_bool) == Some(true) && !ctx.ground_sizes {
        ctx.approximated(LossCode::ApproximatedArcgisSymbol, "symbol sizes in meters on the ground, drawn in points");
    }
    match kind(v) {
        "CIMPointSymbol" => {
            ctx.seen(v);
            if levels.is_some() && !matches!(geometry, GeometryType::Polyline | GeometryType::Polygon) {
                let mut marks: Vec<(Mark, Option<u8>)> = Vec::new();
                for (name, pieces) in marker::by_layer(v, ctx, 0) {
                    let level = level_of(&name, levels);
                    marks.extend(marker::marks(&pieces, ctx).into_iter().map(|m| (m, level)));
                }
                upright(v, ctx);
                return Some(at_points(&marks, ctx));
            }
            let pieces = marker::symbol(v, ctx, 0);
            let marks = marker::marks(&pieces, ctx);
            if !marks.iter().all(|m| m.marker == Marker::Circle && m.offset == [0.0; 2]) {
                upright(v, ctx);
            }
            Some(match geometry {
                GeometryType::Polyline => {
                    // A point symbol on a line: at its middle.
                    let at = Along { at: Placements::MIDDLE, ..Along::default() };
                    lines(marks.iter().map(|m| at.stroke(m, None)).collect(), false)
                }
                GeometryType::Polygon => areas(marks.iter().map(|m| centred(m, [0.0; 2], false)).collect(), false),
                _ => at_points(&marks.into_iter().map(|m| (m, None)).collect::<Vec<_>>(), ctx),
            })
        }
        "CIMLineSymbol" => {
            ctx.seen(v);
            // On a polygon, its edge.
            if geometry == GeometryType::Polygon {
                return Some(areas(fills(v, levels, ctx), levels.is_some()));
            }
            Some(lines(strokes(v, levels, ctx), levels.is_some()))
        }
        "CIMPolygonSymbol" => {
            ctx.seen(v);
            if geometry == GeometryType::Polyline {
                return Some(lines(strokes(v, levels, ctx), levels.is_some()));
            }
            let fills = fills(v, levels, ctx);
            if fills.iter().any(|f| !matches!(f.pattern, FillPattern::Solid | FillPattern::Outline { .. })) {
                upright(v, ctx);
            }
            Some(areas(fills, levels.is_some()))
        }
        // Mesh and other 3D symbols: reported as they are found unread.
        _ => None,
    }
}

/// Notes that a symbol ArcGIS turns with its map stays upright, where the map is turned.
fn upright(v: &Value, ctx: &mut Ctx) {
    if ctx.turned && word(v, "angleAlignment", &["Display", "Map"], SYMBOL, ctx) == "Map" {
        ctx.approximated(SYMBOL, "symbols that turn with the map, drawn upright");
    }
}

/// What a reference to a symbol changes of it.
fn varied(v: &Value, ctx: &mut Ctx) {
    let sizes: Vec<f64> = list(v, "scaleDependentSizeVariation")
        .iter()
        .filter_map(|s| {
            if kind(s) == "CIMScaleDependentSizeVariation" {
                ctx.seen(s);
            }
            num(s, "size")
        })
        .collect();
    if sizes.windows(2).any(|w| matches!(w, [a, b] if (a - b).abs() > 1e-6)) {
        ctx.approximated(LossCode::ApproximatedArcgisSymbol, "symbol sizes that change with the map's scale, drawn at one size");
    }
    let changes = list(v, "primitiveOverrides");
    if !changes.is_empty() {
        for c in changes {
            if kind(c) == "CIMPrimitiveOverride" {
                ctx.seen(c);
            }
        }
        ctx.dropped(LossCode::DroppedArcgisExpression, "symbol properties set by fields or expressions, drawn as the symbol has them");
    }
}

/// A symbol's layers that draw, bottom first; those switched off are read, not drawn.
fn layers<'v>(v: &'v Value, ctx: &mut Ctx) -> Vec<&'v Value> {
    let all = list(v, "symbolLayers");
    if all.len() > MAX_LAYERS {
        ctx.dropped(LossCode::DroppedArcgisSymbol, "symbol layers past the 256th of a symbol");
    }
    let mut on = Vec::new();
    for l in all.iter().take(MAX_LAYERS) {
        if get(l, "enable").is_some_and(|e| e.as_bool() == Some(false)) {
            off(l, ctx, 0);
        } else {
            on.push(l);
        }
    }
    on.reverse();
    on
}

/// Marks all that a switched-off layer holds as read: ArcGIS draws none of it either.
pub(super) fn off(v: &Value, ctx: &mut Ctx, depth: usize) {
    if depth > 64 {
        return;
    }
    match v {
        Value::Object(o) => {
            ctx.seen(v);
            o.values().for_each(|v| off(v, ctx, depth + 1));
        }
        Value::Array(a) => a.iter().for_each(|v| off(v, ctx, depth + 1)),
        _ => {}
    }
}

/// What the geometric effects of a symbol and one of its layers do, in points.
#[derive(Clone, Debug, Default, PartialEq)]
struct Effects {
    dash: Vec<f64>,
    dash_offset: f64,
    dash_ends: DashEnds,
    /// Left of a line, out of a polygon.
    offset: f64,
    /// How an offset's corners are cut, where an effect says.
    corners: Option<LineJoin>,
    cut: [f64; 2],
    /// Only the ring this wide inside a polygon's edge.
    ring: Option<f64>,
    moved: [f64; 2],
    /// The line's corners hold its patterns in place: those of an angle under this, in degrees.
    corners_hold: Option<f64>,
    /// How a dash pattern meets such a corner.
    held: DashEnds,
}

impl Effects {
    fn read(symbol: &Value, layer: &Value, ctx: &mut Ctx) -> Effects {
        let mut fx = Effects::default();
        for e in list(layer, "effects").iter().chain(list(symbol, "effects")).take(64) {
            fx.add(e, ctx);
        }
        fx
    }

    fn say_held(&self, ctx: &mut Ctx) {
        ctx.approximated(LossCode::ApproximatedArcgisSymbol, "patterns fitted to a line's corners, run past them");
    }

    fn add(&mut self, e: &Value, ctx: &mut Ctx) {
        let ends = |v: &str| match v {
            "HalfPattern" => DashEnds::HalfDash,
            "HalfGap" => DashEnds::HalfGap,
            "FullPattern" => DashEnds::FullDash,
            "FullGap" => DashEnds::FullGap,
            _ => DashEnds::Free,
        };
        const ENDINGS: [&str; 6] = ["NoConstraint", "HalfPattern", "HalfGap", "FullPattern", "FullGap", "Custom"];
        match kind(e) {
            "CIMGeometricEffectDashes" => {
                let steps: Vec<f64> = numbers(e, "dashTemplate").into_iter().map(|d| d.max(0.0)).collect();
                // No pattern, or one without gaps, is a solid line.
                let gaps: f64 = steps.iter().skip(1).step_by(2).sum();
                if gaps > 0.0 {
                    let at_corners = word(e, "controlPointEnding", &ENDINGS, SYMBOL, ctx);
                    self.held = ends(at_corners);
                    let ending = word(e, "lineDashEnding", &ENDINGS, SYMBOL, ctx);
                    if ending == "Custom" {
                        ctx.approximated(SYMBOL, "dash patterns ending at a place of their own, run past it");
                    }
                    self.dash_ends = ends(ending);
                    self.dash_offset = if self.dash_ends.is_free() { num_or(e, "offsetAlongLine", 0.0) } else { 0.0 };
                    self.dash = steps;
                }
            }
            "CIMGeometricEffectOffset" => {
                self.offset += num_or(e, "offset", 0.0);
                self.corners = Some(match word(e, "method", &["Mitered", "Bevelled", "Rounded", "Square"], SYMBOL, ctx) {
                    "Mitered" | "Square" => LineJoin::Miter,
                    "Bevelled" => LineJoin::Bevel,
                    _ => LineJoin::Round,
                });
            }
            "CIMGeometricEffectBuffer" => {
                self.offset += num_or(e, "size", 0.0);
                self.corners = Some(LineJoin::Round);
            }
            "CIMGeometricEffectCut" => {
                self.cut = [num_or(e, "beginCut", 0.0).max(0.0), num_or(e, "endCut", 0.0).max(0.0)];
                if num_or(e, "middleCut", 0.0) > 0.0 || flag(e, "invert") {
                    ctx.approximated(LossCode::ApproximatedArcgisSymbol, "lines cut in their middle, drawn whole there");
                }
            }
            "CIMGeometricEffectDonut" => self.ring = num(e, "width").filter(|w| *w > 0.0),
            "CIMGeometricEffectMove" => {
                self.moved = [self.moved[0] + num_or(e, "offsetX", 0.0), self.moved[1] + num_or(e, "offsetY", 0.0)];
                if self.moved.iter().any(|m| m.abs() > 1e-6) {
                    ctx.approximated(LossCode::ApproximatedArcgisSymbol, "symbol layers moved aside, drawn in place");
                }
            }
            // A dash's phase at a line's corners.
            "CIMGeometricEffectAddControlPoints" => {
                self.corners_hold = Some(num_or(e, "angleTolerance", 120.0).rem_euclid(180.0)).filter(|a| *a > 0.0);
            }
            other => {
                // Reported by its type as it is found unread.
                if !other.starts_with("CIMGeometricEffect") {
                    return;
                }
                let name = other.trim_start_matches("CIMGeometricEffect");
                ctx.approximated(
                    LossCode::ApproximatedArcgisSymbol,
                    format!("symbol layers shaped by the {:?} effect, drawn without it", name.chars().take(40).collect::<String>()),
                );
                return;
            }
        }
        ctx.seen(e);
    }

    /// Whether it changes where a line runs.
    fn shifted(&self) -> bool {
        self.offset != 0.0 || self.cut != [0.0; 2] || self.ring.is_some()
    }

    fn fit(&self, join: LineJoin, miter: f64, width: f64) -> Option<LineFit> {
        let dashed = !self.dash.is_empty();
        LineFit {
            // RustGIS's own limit is 4; how sharp a hairline's corners are doesn't show.
            miter: (join == LineJoin::Miter && (miter - 4.0).abs() > 0.01 && width > 1.0).then_some(miter as f32),
            dash_offset: if dashed { points(self.dash_offset) } else { 0.0 },
            ends: if dashed { self.dash_ends } else { DashEnds::Free },
            corner: self.corners_hold.filter(|_| dashed).map(|angle| (180.0 - angle) as f32),
            // (Where the line's own ends are fitted, a corner left free is met by half a dash: the
            // dashes of a line of 121.3 points that ends full are 48.5, two fifths, not a third.)
            corner_ends: if self.held.is_free() && !self.dash_ends.is_free() { DashEnds::HalfDash } else { self.held },
            trim: self.cut.map(points),
        }
        .clamped()
    }
}

/// A stroke layer (solid, or a gradient's or picture's in one colour) as RustGIS's, its offset left
/// for the caller; `None` for one that draws nothing.
fn stroke(l: &Value, fx: &Effects, ctx: &mut Ctx) -> Option<LineStroke> {
    let shown = match kind(l) {
        "CIMSolidStroke" => get(l, "color").and_then(|c| colour(c, ctx)),
        "CIMGradientStroke" => {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "gradient strokes, drawn in one color");
            get(l, "colorRamp").and_then(|r| ramp(r, "", ctx)).map(|r| colour::average(&r))
        }
        "CIMPictureStroke" => {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "picture strokes, drawn in one color");
            get(l, "tintColor").and_then(|c| colour(c, ctx)).filter(|c| *c != Rgba::rgb(255, 255, 255)).or(Some(Rgba::rgb(128, 128, 128)))
        }
        _ => return None,
    };
    ctx.seen(l);
    let width = num_or(l, "width", 0.0);
    let c = shown.filter(|c| c.a() > 0 && width > 0.0)?;
    let (cap, join) = marker::ends(l, ctx);
    let dash: Vec<f32> = fx.dash.iter().map(|d| points(*d)).collect();
    let dash = if dash.is_empty() {
        None
    } else {
        let kept = Dash::new(&dash);
        if kept.is_none() {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "dash patterns longer than RustGIS's, drawn solid");
        }
        kept
    };
    if width * PT > f64::from(MAX_STROKE_WIDTH) {
        ctx.approximated(LossCode::ApproximatedArcgisSymbol, "strokes wider than RustGIS's widest, drawn at it");
    }
    let miter = num_or(l, "miterLimit", 10.0).max(1.0);
    Some(LineStroke {
        color: Some(c),
        width: Some(points(width).min(MAX_STROKE_WIDTH)),
        cap,
        join,
        dash,
        fit: fx.fit(join, miter, width),
        ..LineStroke::default()
    })
}

fn level(l: &Value, levels: Option<&Levels>) -> Option<u8> {
    level_of(text(l, "name"), levels)
}

fn level_of(name: &str, levels: Option<&Levels>) -> Option<u8> {
    // One the list doesn't name draws below those it does.
    levels.map(|known| known.get(name).copied().unwrap_or(0))
}

/// A symbol's layers as strokes on a line, bottom first.
fn strokes(v: &Value, levels: Option<&Levels>, ctx: &mut Ctx) -> Vec<LineStroke> {
    let mut out = Vec::new();
    for l in layers(v, ctx) {
        let fx = Effects::read(v, l, ctx);
        let level = level(l, levels);
        let mut made = match kind(l) {
            "CIMVectorMarker" | "CIMCharacterMarker" | "CIMPictureMarker" => {
                let pieces = marker::layer(l, ctx, 0);
                let marks = marker::marks(&pieces, ctx);
                let places = Along::read(l, ctx);
                if fx.corners_hold.is_some()
                    && !matches!(get(l, "markerPlacement").map_or("", |p| text(p, "controlPointPlacement")), "" | "NoConstraint")
                {
                    fx.say_held(ctx);
                }
                places.iter().flat_map(|p| marks.iter().map(|m| p.stroke(m, Some(&fx)))).collect()
            }
            "CIMSolidFill" | "CIMHatchFill" | "CIMGradientFill" | "CIMPictureFill" => {
                // A line has no inside.
                off(l, ctx, 0);
                Vec::new()
            }
            _ => stroke(l, &fx, ctx).into_iter().map(|s| LineStroke { offset: points(-fx.offset), ..s }).collect(),
        };
        made.iter_mut().for_each(|s| s.level = level);
        out.extend(made);
    }
    if out.len() > crate::symbology::MAX_STROKES {
        ctx.dropped(LossCode::DroppedArcgisSymbol, "strokes past the 16 a line stacks");
        // The topmost show most.
        out.drain(..out.len() - crate::symbology::MAX_STROKES);
    }
    out.into_iter().map(LineStroke::clamped).collect()
}

/// Strokes as a line's symbol: one plain one the symbol's own.
fn lines(strokes: Vec<LineStroke>, levels: bool) -> Drawn {
    let mut out = Drawn::hidden();
    let Some(top) = strokes.iter().rev().find(|s| s.markers.is_none()).or(strokes.last()) else { return out };
    // Of a line, for its legend and tools: its topmost stroke's.
    let c = top.color.unwrap_or(Rgba::TRANSPARENT);
    out.symbol = Symbol { fill: c, stroke: c, stroke_width: top.width.unwrap_or(1.0), size: 6.0, marker: Marker::Circle };
    let plain = |s: &LineStroke| *s == LineStroke { color: s.color, width: s.width, ..LineStroke::default() };
    if levels || !matches!(strokes.as_slice(), [s] if plain(s)) {
        out.strokes = strokes;
    }
    out
}

/// Marks about a point, each at its level if any: one in its middle the symbol's own marker.
fn at_points(marks: &[(Mark, Option<u8>)], ctx: &mut Ctx) -> Drawn {
    let mut out = Drawn::hidden();
    let Some(first) = marks.iter().map(|m| &m.0).max_by(|a, b| a.size.total_cmp(&b.size)) else { return out };
    let (stroke, stroke_width) = first.outline.unwrap_or((Rgba::TRANSPARENT, 0.0));
    let size = first.size.clamp(1.0, MAX_MARKER_SIZE);
    out.symbol = Symbol { fill: first.fill, stroke, stroke_width, size, marker: first.marker };
    let alone = marks.len() == 1
        && first.offset == [0.0; 2]
        && first.angle == 0.0
        && first.size <= MAX_MARKER_SIZE
        && marks.iter().all(|m| m.1.is_none());
    if !alone {
        let place = |(m, level): &(Mark, Option<u8>)| LineStroke {
            level: *level,
            offset: m.offset[1],
            markers: Some(LineMarkers { offset_along: m.offset[0], ..on_mark(m) }),
            ..mark_stroke(m)
        };
        if marks.len() > crate::symbology::MAX_STROKES {
            ctx.dropped(LossCode::DroppedArcgisSymbol, "marks past the 16 a point stacks");
        }
        out.strokes = marks.iter().rev().take(crate::symbology::MAX_STROKES).rev().map(|m| place(m).clamped()).collect();
    }
    out
}

fn mark_stroke(m: &Mark) -> LineStroke {
    LineStroke { color: Some(m.fill), width: Some(m.outline.map_or(0.0, |o| o.1)), ..LineStroke::default() }
}

fn on_mark(m: &Mark) -> LineMarkers {
    LineMarkers {
        mark: LineMark::Marker(m.marker),
        size: m.size,
        angle: m.angle,
        outline: m.outline.map(|o| o.0),
        ..LineMarkers::default()
    }
}

/// Where a marker layer sits along a line ([`LineMarkers`]), in RustGIS's points.
#[derive(Clone, Copy, Debug)]
struct Along {
    at: Placements,
    interval: f32,
    along: f32,
    ends: MarkerEnds,
    /// Turned with the line.
    turns: bool,
    /// Turned half round.
    flipped: bool,
    /// Right of the line.
    aside: f32,
}

impl Default for Along {
    fn default() -> Self {
        Along {
            at: Placements::MIDDLE,
            interval: LineMarkers::default().interval,
            along: 0.0,
            ends: MarkerEnds::Free,
            turns: true,
            flipped: false,
            aside: 0.0,
        }
    }
}

impl Along {
    fn stroke(&self, m: &Mark, fx: Option<&Effects>) -> LineStroke {
        // A mark beside its point: shifted along and across the line, as the point's turn has it.
        let turn = f64::from(m.angle).to_radians();
        let [x, y] = m.offset.map(f64::from);
        let (x, y) = ((x * turn.cos() - y * turn.sin()) as f32, (x * turn.sin() + y * turn.cos()) as f32);
        let (x, y) = if self.flipped { (-x, -y) } else { (x, y) };
        LineStroke {
            offset: self.aside + y + fx.map_or(0.0, |fx| points(-fx.offset)),
            markers: Some(LineMarkers {
                at: self.at,
                interval: self.interval,
                // Back from a line's end.
                offset_along: self.along + if self.at == Placements::LAST { -x } else { x },
                rotate: self.turns,
                angle: if self.flipped { (m.angle + 180.0) % 360.0 } else { m.angle },
                ends: self.ends,
                ..on_mark(m)
            }),
            ..mark_stroke(m)
        }
    }

    /// Where the placement of the marker layer `l` puts its markers on a line; none where that is
    /// nowhere, or not on a line.
    fn read(l: &Value, ctx: &mut Ctx) -> Vec<Along> {
        const ENDINGS: [&str; 5] = ["NoConstraint", "WithMarkers", "WithFullGap", "WithHalfGap", "Custom"];
        let Some(p) = get(l, "markerPlacement") else { return vec![Along::default()] };
        let turns = get(p, "angleToLine").is_none_or(|a| a.as_bool() != Some(false));
        let base = Along { turns, aside: points(-num_or(p, "offset", 0.0)), ..Along::default() };
        let one = |at: Placements, along: f64| Along { at, along: points(along), ..base };
        let made = match kind(p) {
            "CIMMarkerPlacementAlongLineSameSize" | "CIMMarkerPlacementAlongLineRandomSize" | "CIMMarkerPlacementAlongLineVariableSize" => {
                if kind(p) != "CIMMarkerPlacementAlongLineSameSize" {
                    ctx.approximated(LossCode::ApproximatedArcgisSymbol, "markers of varying size along lines, drawn at one size");
                }
                let steps: Vec<f64> = numbers(p, "placementTemplate").into_iter().filter(|s| *s > 0.0).take(16).collect();
                let whole: f64 = steps.iter().sum();
                if whole <= 0.0 {
                    ctx.seen(p);
                    return Vec::new();
                }
                let ending = word(p, "endings", &ENDINGS, SYMBOL, ctx);
                if ending == "Custom" {
                    ctx.approximated(SYMBOL, "markers along lines ending at a place of their own, run past it");
                }
                let ends = match ending {
                    "WithMarkers" => MarkerEnds::AtEnds,
                    "WithFullGap" => MarkerEnds::FullGap,
                    "WithHalfGap" => MarkerEnds::HalfGap,
                    _ => MarkerEnds::Free,
                };
                // How far into the pattern the line starts: half its first step between half gaps
                // (from the middle of an interval, where RustGIS has them).
                let start = match ends {
                    MarkerEnds::Free => num_or(p, "offsetAlongLine", 0.0),
                    MarkerEnds::HalfGap => (steps.first().copied().unwrap_or(whole) + whole) / 2.0,
                    _ => 0.0,
                };
                let mut at = 0.0;
                let mut out = Vec::new();
                for s in &steps {
                    // Between the ends, a pattern's later markers keep their place in it.
                    let along = (at - start).rem_euclid(whole);
                    out.push(Along { interval: points(whole), along: points(along), ends, ..one(Placements::INTERVAL, 0.0) });
                    at += s;
                }
                out
            }
            "CIMMarkerPlacementOnLine" => {
                let from = num_or(p, "startPointOffset", 0.0);
                match word(p, "relativeTo", &["LineMiddle", "LineBeginning", "LineEnd", "SegmentMidpoint"], SYMBOL, ctx) {
                    "LineBeginning" => vec![one(Placements::FIRST, from)],
                    "LineEnd" => vec![one(Placements::LAST, from)],
                    "SegmentMidpoint" => vec![one(Placements::SEGMENT_MIDDLES, from)],
                    _ => vec![one(Placements::MIDDLE, from)],
                }
            }
            "CIMMarkerPlacementAtExtremities" => {
                let from = num_or(p, "offsetAlongLine", 0.0);
                // Facing out at both ends.
                let begin = Along { flipped: turns, ..one(Placements::FIRST, from) };
                let end = one(Placements::LAST, from);
                match word(p, "extremityPlacement", &["Both", "JustBegin", "JustEnd", "None"], SYMBOL, ctx) {
                    "JustBegin" => vec![begin],
                    "JustEnd" => vec![end],
                    "None" => Vec::new(),
                    _ => vec![begin, end],
                }
            }
            "CIMMarkerPlacementAtRatioPositions" => {
                let flip = flag(p, "flipFirst");
                let mut out = Vec::new();
                for (i, r) in numbers(p, "positionArray").into_iter().take(16).enumerate() {
                    let place = if r <= 0.0 {
                        one(Placements::FIRST, num_or(p, "beginPosition", 0.0))
                    } else if r >= 1.0 {
                        one(Placements::LAST, num_or(p, "endPosition", 0.0))
                    } else {
                        if (r - 0.5).abs() > 1e-3 {
                            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "markers part way along lines, drawn at their middle");
                        }
                        one(Placements::MIDDLE, 0.0)
                    };
                    out.push(Along { flipped: i == 0 && flip, ..place });
                }
                out
            }
            "CIMMarkerPlacementOnVertices" => {
                let (inner, ends) = (flag(p, "placeOnRegularVertices"), flag(p, "placeOnEndPoints"));
                let mut out = Vec::new();
                match (inner, ends) {
                    (true, true) => out.push(one(Placements::VERTICES, 0.0)),
                    (true, false) => out.push(one(Placements::INNER_VERTICES, 0.0)),
                    (false, true) => out.extend([one(Placements::FIRST, 0.0), one(Placements::LAST, 0.0)]),
                    (false, false) => {}
                }
                out
            }
            "CIMMarkerPlacementAtMeasuredUnits" => {
                ctx.dropped(LossCode::DroppedArcgisSymbol, "markers at a line's measures");
                Vec::new()
            }
            "CIMMarkerPlacementInsidePolygon" | "CIMMarkerPlacementPolygonCenter" | "CIMMarkerPlacementAroundPolygon" => Vec::new(),
            _ => return vec![Along::default()],
        };
        ctx.seen(p);
        made
    }
}

/// A mark in the middle of a polygon, `offset` (right, up; points of ArcGIS) from it.
fn centred(m: &Mark, offset: [f64; 2], clip: bool) -> FillLayer {
    let turn = m.angle.to_radians();
    let [x, y] = m.offset;
    FillLayer {
        color: Some(m.fill),
        pattern: FillPattern::Center {
            marker: m.marker,
            size: m.size,
            outline: m.outline.map(|o| o.0),
            outline_width: m.outline.map_or(0.0, |o| o.1),
            offset: [x * turn.cos() - y * turn.sin() + points(offset[0]), x * turn.sin() + y * turn.cos() - points(offset[1])],
            angle: m.angle,
            clip,
        },
        level: None,
    }
}

/// Marks on a grid inside a polygon.
fn dotted(marks: &[Mark], step: [f64; 2], shift: bool, offset: [f64; 2], scatter: Option<Scatter>, ctx: &mut Ctx) -> Vec<FillLayer> {
    let mut out = Vec::new();
    for m in marks {
        if m.angle != 0.0 {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "turned characters and pictures in fills, drawn upright");
        }
        let [x, y] = m.offset;
        out.push(FillLayer {
            color: Some(m.fill),
            pattern: FillPattern::Dots {
                marker: m.marker,
                size: m.size,
                outline: m.outline.map(|o| o.0),
                outline_width: m.outline.map_or(0.0, |o| o.1),
                spacing: step.map(|s| points(s).max(1.0)),
                displacement: [if shift { points(step[0]) / 2.0 } else { 0.0 }, 0.0],
                // ArcGIS sets a marker on the grid's own point, RustGIS half a step from it.
                // (Whole rounds of the grid left out.)
                offset: [
                    x + points((offset[0] - step[0] / 2.0) % (2.0 * step[0])),
                    y - points((offset[1] + step[1] / 2.0) % (2.0 * step[1])),
                ],
                scatter,
            },
            level: None,
        });
    }
    out
}

/// A symbol's layers as fills of a polygon, its strokes among them, bottom first.
fn fills(v: &Value, levels: Option<&Levels>, ctx: &mut Ctx) -> Vec<FillLayer> {
    let mut out: Vec<FillLayer> = Vec::new();
    let of = |color: Option<Rgba>, pattern: FillPattern| FillLayer { color, pattern, level: None };
    let inside = kind(v) == "CIMPolygonSymbol";
    for l in layers(v, ctx) {
        let fx = Effects::read(v, l, ctx);
        let mut made: Vec<FillLayer> = match kind(l) {
            "CIMSolidFill" => {
                ctx.seen(l);
                match get(l, "color").and_then(|c| colour(c, ctx)).filter(|c| inside && c.a() > 0) {
                    None => Vec::new(),
                    Some(c) => vec![match fx.ring {
                        // As a line as wide as the ring, inside the edge.
                        Some(w) => of(Some(c), FillPattern::Outline { stroke: inner_ring(c, w) }),
                        None if fx.offset != 0.0 => of(Some(c), FillPattern::Grown { distance: points(fx.offset) }),
                        None => of(Some(c), FillPattern::Solid),
                    }],
                }
            }
            "CIMHatchFill" if inside => hatch(l, ctx),
            "CIMGradientFill" if inside => gradient(l, ctx).into_iter().collect(),
            "CIMPictureFill" if inside => pictured(l, ctx),
            "CIMHatchFill" | "CIMGradientFill" | "CIMPictureFill" => {
                off(l, ctx, 0);
                Vec::new()
            }
            "CIMVectorMarker" | "CIMCharacterMarker" | "CIMPictureMarker" => {
                let pieces = marker::layer(l, ctx, 0);
                let marks = marker::marks(&pieces, ctx);
                placed(l, &marks, &fx, ctx)
            }
            _ => stroke(l, &fx, ctx)
                .map(|s| {
                    // Of an offset edge, its corners are the offset's.
                    let join = if fx.offset != 0.0 && s.dash.is_none() { fx.corners.unwrap_or(s.join) } else { s.join };
                    of(s.color, FillPattern::Outline { stroke: LineStroke { offset: points(-fx.offset), join, ..s } })
                })
                .into_iter()
                .collect(),
        };
        if fx.shifted() && !made.iter().all(|f| matches!(f.pattern, FillPattern::Outline { .. } | FillPattern::Grown { .. })) {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "patterned fills grown or shrunk by an effect, drawn to the edge");
        }
        let level = level(l, levels);
        made.iter_mut().for_each(|f| f.level = level);
        out.extend(made);
    }
    if out.len() > crate::fills::MAX_FILLS {
        ctx.dropped(LossCode::DroppedArcgisSymbol, "symbol layers past the 16 a polygon stacks");
        out.drain(..out.len() - crate::fills::MAX_FILLS);
    }
    out.into_iter().map(FillLayer::clamped).collect()
}

fn inner_ring(c: Rgba, width: f64) -> LineStroke {
    let w = points(width);
    LineStroke { color: Some(c), width: Some(w), offset: w / 2.0, join: LineJoin::Miter, cap: LineCap::Butt, ..LineStroke::default() }
}

/// Markers of the layer `l` where it places them in or on a polygon.
fn placed(l: &Value, marks: &[Mark], fx: &Effects, ctx: &mut Ctx) -> Vec<FillLayer> {
    let Some(p) = get(l, "markerPlacement") else { return marks.iter().map(|m| centred(m, [0.0; 2], false)).collect() };
    let shift = [num_or(p, "offsetX", 0.0), num_or(p, "offsetY", 0.0)];
    match kind(p) {
        "CIMMarkerPlacementInsidePolygon" => {
            ctx.seen(p);
            let step = [num_or(p, "stepX", 10.0), num_or(p, "stepY", 10.0)];
            if !step.iter().all(|s| *s > 0.0) {
                return Vec::new();
            }
            let random = word(p, "gridType", &["Fixed", "Random", "RandomFixedQuantity"], SYMBOL, ctx).starts_with("Random");
            let scatter = random.then(|| {
                ctx.approximated(SYMBOL, "randomly placed fill markers, strewn as thickly but not each in ArcGIS's place");
                // In percent of a third of a step each way, two thirds of the cell: as measured of 4,272
                // markers 3 apart that ArcGIS drew at 85, spread evenly to 0.85 each way. (The seed is any
                // whole number.)
                let amount = (num_or(p, "randomness", 100.0) / 150.0).clamp(0.0, 2.0 / 3.0) as f32;
                Scatter { amount, seed: num_or(p, "seed", 0.0) as i64 as u32 }
            });
            if num_or(p, "gridAngle", 0.0) != 0.0 {
                ctx.approximated(LossCode::ApproximatedArcgisSymbol, "grids of fill markers turned at an angle, drawn upright");
            }
            if !matches!(
                word(p, "clipping", &["ClipAtBoundary", "RemoveIfCenterOutsideBoundary", "DoNotTouchBoundary", "DoNotClip"], SYMBOL, ctx),
                "" | "ClipAtBoundary"
            ) {
                ctx.approximated(LossCode::ApproximatedArcgisSymbol, "fill markers kept whole at a polygon's edge, cut at it");
            }
            dotted(marks, step, flag(p, "shiftOddRows"), shift, scatter, ctx)
        }
        "CIMMarkerPlacementPolygonCenter" => {
            ctx.seen(p);
            let method = word(p, "method", &["OnPolygon", "CenterOfMass", "BoundingBoxCenter"], SYMBOL, ctx);
            if !matches!(method, "" | "OnPolygon") {
                ctx.approximated(SYMBOL, "markers at a polygon's center of mass or its box's center, drawn at a center inside it");
            }
            let clip = flag(p, "clipAtBoundary");
            marks.iter().map(|m| centred(m, shift, clip)).collect()
        }
        "CIMMarkerPlacementAroundPolygon" => {
            ctx.seen(p);
            ctx.dropped(LossCode::DroppedArcgisSymbol, "markers beside polygons");
            Vec::new()
        }
        // Along its edge.
        _ => Along::read(l, ctx)
            .iter()
            .flat_map(|a| marks.iter().map(|m| a.stroke(m, Some(fx))))
            .map(|stroke| FillLayer { color: stroke.color, pattern: FillPattern::Outline { stroke }, level: None })
            .collect(),
    }
}

/// A hatch: its line symbol's strokes, each as parallel lines of its own.
fn hatch(l: &Value, ctx: &mut Ctx) -> Vec<FillLayer> {
    ctx.seen(l);
    let (angle, gap) = (num_or(l, "rotation", 0.0), num_or(l, "separation", 5.0));
    let Some(line) = get(l, "lineSymbol") else { return Vec::new() };
    ctx.seen(line);
    let (sin, cos) = angle.to_radians().sin_cos();
    // The shift across the lines, down for level ones.
    let across = num_or(l, "offsetX", 0.0) * sin - num_or(l, "offsetY", 0.0) * cos;
    let mut out = Vec::new();
    for s in layers(line, ctx) {
        if matches!(kind(s), "CIMVectorMarker" | "CIMCharacterMarker" | "CIMPictureMarker") {
            out.extend(hatched_marks(s, angle, gap, ctx));
            continue;
        }
        let fx = Effects::read(line, s, ctx);
        let Some(stroke) = stroke(s, &fx, ctx) else { continue };
        let offset = points(across - fx.offset);
        let (angle, spacing, width) = (angle as f32, points(gap), stroke.width.unwrap_or(1.0));
        if spacing <= width {
            // Lines that touch: all of it.
            out.push(FillLayer { color: stroke.color, pattern: FillPattern::Solid, level: None });
            continue;
        }
        let pattern = if stroke.dash.is_none() {
            FillPattern::Hatch { angle, spacing, width, offset }
        } else {
            FillPattern::Lines { angle, spacing, offset, stroke: LineStroke { offset: 0.0, ..stroke } }
        };
        out.push(FillLayer { color: stroke.color, pattern, level: None });
    }
    out
}

/// The markers along a hatch's lines, on the grid they make where that is upright.
fn hatched_marks(l: &Value, angle: f64, gap: f64, ctx: &mut Ctx) -> Vec<FillLayer> {
    let upright = (angle / 90.0 - (angle / 90.0).round()).abs() < 1e-3;
    let pieces = marker::layer(l, ctx, 0);
    let marks = marker::marks(&pieces, ctx);
    let places = Along::read(l, ctx);
    let Some(place) = places.first().filter(|p| upright && p.at == Placements::INTERVAL) else {
        ctx.dropped(LossCode::DroppedArcgisSymbol, "markers along the lines of a hatch");
        return Vec::new();
    };
    let along = f64::from(place.interval) / PT;
    let level = ((angle / 90.0).round() as i64).rem_euclid(2) == 0;
    dotted(&marks, if level { [along, gap] } else { [gap, along] }, false, [0.0; 2], None, ctx)
}

/// A gradient fill: across, out from the middle, or in from the edge.
fn gradient(l: &Value, ctx: &mut Ctx) -> Option<FillLayer> {
    ctx.seen(l);
    let shades = get(l, "colorRamp").and_then(|r| ramp(r, "", ctx))?;
    ctx.approximated(LossCode::ApproximatedArcgisSymbol, "gradient fills, their extent only near ArcGIS's");
    // How much of the way the ramp takes; the rest is its last colour.
    let part = if word(l, "gradientSizeUnits", &["Relative", "Absolute"], SYMBOL, ctx) == "Absolute" {
        1.0
    } else {
        (num_or(l, "gradientSize", 100.0) / 100.0).clamp(0.01, 1.0) as f32
    };
    let discrete = word(l, "gradientType", &["Discrete", "Continuous"], SYMBOL, ctx) == "Discrete";
    let classes = num_or(l, "interval", 5.0).clamp(2.0, 14.0) as usize;
    let n = if discrete { classes } else { 12 };
    let stops = |outward: bool| {
        let stop = |i: usize| {
            let t = i as f32 / n as f32;
            // (From the middle, the ramp runs the other way.)
            let color = if discrete { shades.at(f64::from(i as u32) / (n - 1).max(1) as f64) } else { shades.at(f64::from(t)) };
            Stop { at: if outward { 1.0 - t * part } else { t * part }, color }
        };
        let mut all: Vec<Stop> = (0..if discrete { n } else { n + 1 }).map(stop).collect();
        if outward {
            all.reverse();
        }
        Stops::new(all)
    };
    let (first, last) = (shades.at(0.0), shades.at(1.0));
    let method = word(l, "gradientMethod", &["Linear", "Rectangular", "Circular", "Buffered"], SYMBOL, ctx);
    let (color, pattern) = match method {
        "Buffered" | "Rectangular" => {
            (first, FillPattern::Shapeburst { color2: last, stops: stops(false), discrete, distance: None, blur: 0, ignore_rings: false })
        }
        "Circular" => (
            last,
            FillPattern::Gradient {
                shape: GradientShape::Radial,
                color2: first,
                stops: stops(true),
                discrete,
                from: GradientPoint::At([0.5, 0.5]),
                to: GradientPoint::At([1.0, 1.0]),
                spread: Spread::default(),
                angle: 0.0,
                in_view: false,
            },
        ),
        _ => (
            first,
            FillPattern::Gradient {
                shape: GradientShape::Linear,
                color2: last,
                stops: stops(false),
                discrete,
                from: GradientPoint::At([0.0, 0.5]),
                to: GradientPoint::At([1.0, 0.5]),
                spread: Spread::default(),
                angle: num_or(l, "angle", 0.0) as f32,
                in_view: false,
            },
        ),
    };
    Some(FillLayer { color: Some(color), pattern, level: None })
}

/// A picture fill: its picture side by side.
fn pictured(l: &Value, ctx: &mut Ctx) -> Vec<FillLayer> {
    ctx.seen(l);
    let mut out = Vec::new();
    if let Some(c) = get(l, "backgroundColor").and_then(|c| colour(c, ctx)).filter(|c| c.a() > 0) {
        out.push(FillLayer { color: Some(c), pattern: FillPattern::Solid, level: None });
    }
    if let Some((picture, aspect)) = image::read(l, ctx) {
        let height = num_or(l, "height", 48.0).max(0.1);
        let width = height / aspect * num_or(l, "scaleX", 1.0).abs().max(0.01);
        // A tile smaller than a pixel, there for its colour, is drawn a few at once.
        let few = (1.0 / (height.min(width) * PT)).ceil().clamp(1.0, 100.0);
        let (height, width) = (height * few, width * few);
        if num_or(l, "rotation", 0.0) != 0.0 {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "turned picture fills, drawn upright");
        }
        let m = Mark {
            marker: Marker::Picture(picture),
            size: points(height / aspect),
            fill: Rgba::rgb(0, 0, 0),
            outline: None,
            offset: [0.0; 2],
            angle: 0.0,
        };
        // (By its lower left corner, not its middle.)
        let offset = [num_or(l, "offsetX", 0.0) + width / 2.0, num_or(l, "offsetY", 0.0) + height / 2.0];
        out.extend(dotted(&[m], [width, height], false, offset, None, ctx));
    }
    out
}

/// A stack of fills as a polygon's symbol: a plain fill and a plain line on top the symbol's own.
fn areas(mut fills: Vec<FillLayer>, levels: bool) -> Drawn {
    let mut out = Drawn::hidden();
    let solid = fills.iter().rev().find(|f| f.pattern == FillPattern::Solid).or(fills.iter().rev().find(|f| {
        // Of a patterned polygon, for its legend and tools: its pattern's colour.
        !matches!(f.pattern, FillPattern::Outline { .. })
    }));
    out.symbol.fill = solid.and_then(|f| f.color).unwrap_or(Rgba::TRANSPARENT);
    out.symbol.size = 6.0;
    if levels {
        out.fills = fills;
        return out;
    }
    // RustGIS joins a polygon's own outline round; how a thin line's corners are cut doesn't show.
    let plain = |s: &LineStroke| {
        let s = LineStroke { cap: LineCap::Round, join: if s.width.unwrap_or(0.0) <= 2.0 { LineJoin::Round } else { s.join }, ..*s };
        s == LineStroke { color: s.color, width: s.width, ..LineStroke::default() }
    };
    if let Some(FillLayer { pattern: FillPattern::Outline { stroke }, .. }) = fills.last()
        && plain(stroke)
    {
        out.symbol.stroke = stroke.color.unwrap_or(Rgba::TRANSPARENT);
        out.symbol.stroke_width = stroke.width.unwrap_or(0.0);
        fills.pop();
    }
    if !matches!(fills.as_slice(), [] | [FillLayer { pattern: FillPattern::Solid, .. }]) {
        out.fills = fills;
    }
    out
}
