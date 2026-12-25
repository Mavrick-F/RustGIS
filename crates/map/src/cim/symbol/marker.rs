//! Markers: vector, character and picture marker layers taken apart into what they draw about
//! their point ([`Piece`]), and put together again as few RustGIS markers as draw the same
//! ([`marks`]): a plain circle or square where that is all there is, else an SVG picture of all
//! the areas and lines, with characters and images as marks of their own.

use std::collections::HashSet;

use base64::Engine;
use serde_json::Value;

use super::colour::{average, colour, ramp};
use super::glyph;
use super::glyph::FontGlyph;
use super::image;
use super::shape::{self, Affine, Bounds, Path, Seg, bounds, circle, moved, square, svg};
use super::value::{flag, get, list, num, num_or, text, word};
use super::{Effects, layers};
use crate::cim::{Ctx, PT, kind};
use crate::symbology::{Glyph, LineCap, LineJoin, MAX_LINE_MARKER_SIZE, Marker, Picture};
use crate::{Rgba, cim::NoteKind};
use rustgis_data::loss::LossCode;

const SYMBOL: LossCode = LossCode::ApproximatedArcgisSymbol;

/// How deep markers may hold markers.
const MAX_DEPTH: usize = 4;
/// The most pieces one marker is made of.
const MAX_PIECES: usize = 2000;

/// The line round a shape.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pen {
    pub colour: Rgba,
    /// In points.
    pub width: f64,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter: f64,
    pub dash: Vec<f64>,
}

/// Something a marker draws, in ArcGIS points about the marker's point, y up.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Piece {
    /// An area and its line; `wound` where a font's outline is filled by its turns (nonzero), so
    /// parts lying over each other leave no hole.
    Ink {
        path: Path,
        wound: bool,
        fill: Option<Rgba>,
        pen: Option<Pen>,
    },
    Glyph {
        glyph: Glyph,
        size: f64,
        at: [f64; 2],
        angle: f64,
        colour: Rgba,
        outline: Option<(Rgba, f64)>,
    },
    Image {
        picture: Picture,
        width: f64,
        aspect: f64,
        at: [f64; 2],
        angle: f64,
    },
}

impl Piece {
    /// It moved by `t`, its lines `pen` times as wide.
    fn moved(self, t: Affine, pen: f64) -> Piece {
        match self {
            Piece::Ink { path, wound, fill, pen: line } => Piece::Ink {
                path: moved(&path, t),
                wound,
                fill,
                pen: line.map(|l| Pen { width: l.width * pen, dash: l.dash.iter().map(|d| d * pen).collect(), ..l }),
            },
            Piece::Glyph { glyph, size, at, angle, colour, outline } => Piece::Glyph {
                glyph,
                size: size * t.size(),
                at: t.on(at),
                angle: angle + t.angle(),
                colour,
                outline: outline.map(|(c, w)| (c, w * pen)),
            },
            Piece::Image { picture, width, aspect, at, angle } => {
                Piece::Image { picture, width: width * t.size(), aspect, at: t.on(at), angle: angle + t.angle() }
            }
        }
    }

    fn reach(&self) -> Option<Bounds> {
        match self {
            Piece::Ink { path, pen, .. } => {
                let past = pen.as_ref().map_or(0.0, |p| {
                    // A mitred corner reaches further than half the line's width.
                    p.width / 2.0 * if p.join == LineJoin::Miter { p.miter.clamp(1.0, 3.0) } else { 1.0 }
                });
                bounds(path).map(|b| b.grown(past))
            }
            Piece::Glyph { size, at, .. } => Some(Bounds([at[0], at[1], at[0], at[1]]).grown(size / 2.0)),
            Piece::Image { width, aspect, at, .. } => Some(Bounds([at[0], at[1], at[0], at[1]]).grown(width * aspect.max(1.0) / 2.0)),
        }
    }
}

/// One marker as RustGIS draws it about a point: sizes in RustGIS's points, the offset right and
/// down before the turn (degrees clockwise) that turns it too.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Mark {
    pub marker: Marker,
    /// Its width.
    pub size: f32,
    pub fill: Rgba,
    pub outline: Option<(Rgba, f32)>,
    pub offset: [f32; 2],
    pub angle: f32,
}

/// What a point symbol draws, bottom first; its layers that sit where a placement puts them are
/// read as at the point.
pub(super) fn symbol(v: &Value, ctx: &mut Ctx, depth: usize) -> Vec<Piece> {
    by_layer(v, ctx, depth).into_iter().flat_map(|(_, p)| p).collect()
}

/// [`symbol`]'s pieces layer by layer, each with the layer's name.
pub(super) fn by_layer(v: &Value, ctx: &mut Ctx, depth: usize) -> Vec<(String, Vec<Piece>)> {
    if depth > MAX_DEPTH {
        ctx.dropped(LossCode::DroppedArcgisSymbol, "markers nested deeper than RustGIS reads");
        return Vec::new();
    }
    ctx.seen(v);
    let mut out = Vec::new();
    for l in layers(v, ctx) {
        out.push((text(l, "name").to_string(), layer(l, ctx, depth)));
    }
    let angle = num_or(v, "angle", 0.0);
    if angle != 0.0 {
        let turned = |p: Vec<Piece>| p.into_iter().map(|p| p.moved(Affine::turn(angle), 1.0)).collect();
        out = out.into_iter().map(|(name, p)| (name, turned(p))).collect();
    }
    if let Some(halo) = get(v, "haloSymbol") {
        let width = num_or(v, "haloSize", 1.0);
        let fill = area_colour(halo, ctx);
        if let Some(c) = fill.filter(|c| c.a() > 0 && width > 0.0) {
            // Under the whole symbol, with its lowest layer.
            let under = out.iter().flat_map(|(_, p)| halo_of(p, c, width)).collect::<Vec<_>>();
            if let Some((_, first)) = out.first_mut() {
                first.splice(0..0, under);
            }
        }
    }
    if get(v, "callout").is_some_and(|c| !kind(c).is_empty()) {
        ctx.dropped(LossCode::DroppedArcgisSymbol, "symbol callouts");
    }
    out
}

/// The shapes of `pieces` grown by `width` in `c`.
fn halo_of(pieces: &[Piece], c: Rgba, width: f64) -> Vec<Piece> {
    let round = |w: f64| Pen { colour: c, width: w, cap: LineCap::Round, join: LineJoin::Round, miter: 4.0, dash: Vec::new() };
    let grown = pieces.iter().filter_map(|p| match p {
        Piece::Ink { path, wound, fill, pen } => Some(Piece::Ink {
            path: path.clone(),
            wound: *wound,
            fill: fill.map(|_| c),
            pen: Some(round(pen.as_ref().map_or(0.0, |p| p.width) + 2.0 * width)),
        }),
        Piece::Glyph { glyph, size, at, angle, .. } => {
            Some(Piece::Glyph { glyph: *glyph, size: *size, at: *at, angle: *angle, colour: c, outline: Some((c, 2.0 * width)) })
        }
        Piece::Image { .. } => None,
    });
    grown.collect()
}

/// A polygon symbol's colour, for what is drawn in one: its topmost fill's.
fn area_colour(v: &Value, ctx: &mut Ctx) -> Option<Rgba> {
    let (found, outline) = area_look(v, ctx);
    if outline.is_some() {
        ctx.approximated(SYMBOL, "outlines of halos, not drawn");
    }
    found
}

/// A polygon symbol's colour and outline, each its topmost that shows, for what has one of each.
fn area_look(v: &Value, ctx: &mut Ctx) -> (Option<Rgba>, Option<Pen>) {
    ctx.seen(v);
    let (mut found, mut outline) = (None, None);
    for l in layers(v, ctx) {
        match kind(l) {
            "CIMSolidFill" => {
                ctx.seen(l);
                found = get(l, "color").and_then(|c| colour(c, ctx)).or(found);
            }
            "CIMSolidStroke" => {
                let fx = Effects::read(v, l, ctx);
                outline = pen(l, &fx, ctx).or(outline);
            }
            "CIMGradientFill" | "CIMHatchFill" | "CIMPictureFill" => found = flat(l, ctx).or(found),
            _ => {}
        }
    }
    (found, outline)
}

/// What a marker symbol layer draws about its point, its placement aside, bottom first.
pub(super) fn layer(v: &Value, ctx: &mut Ctx, depth: usize) -> Vec<Piece> {
    let pieces = match kind(v) {
        "CIMVectorMarker" => vector(v, ctx, depth),
        "CIMCharacterMarker" => character(v, ctx),
        "CIMPictureMarker" => picture(v, ctx),
        // A fill or stroke has nothing to draw on at a point; what 3D symbols hold is reported unread.
        _ => return Vec::new(),
    };
    ctx.seen(v);
    // Turned about the anchor, then shifted.
    let turn = num_or(v, "rotation", 0.0) * if flag(v, "rotateClockwise") { -1.0 } else { 1.0 };
    let t = Affine::turn(turn).then(Affine::shift(num_or(v, "offsetX", 0.0), num_or(v, "offsetY", 0.0)));
    if t == Affine::ONE { pieces } else { pieces.into_iter().map(|p| p.moved(t, 1.0)).collect() }
}

/// How far a marker `w` by `h` points moves for its anchor point to be at the point.
fn anchor(v: &Value, w: f64, h: f64, ctx: &mut Ctx) -> Affine {
    let Some(a) = get(v, "anchorPoint") else { return Affine::ONE };
    let (x, y) = (num_or(a, "x", 0.0), num_or(a, "y", 0.0));
    let (w, h) = if word(v, "anchorPointUnits", &["Relative", "Absolute"], SYMBOL, ctx) == "Absolute" { (1.0, 1.0) } else { (w, h) };
    Affine::shift(-x * w, -y * h)
}

fn vector(v: &Value, ctx: &mut Ctx, depth: usize) -> Vec<Piece> {
    let graphics = list(v, "markerGraphics");
    let given = get(v, "frame").and_then(Bounds::read);
    let ink = || {
        let all = graphics.iter().filter_map(|g| get(g, "geometry"));
        all.filter_map(|g| shape::path(g).and_then(|p| bounds(&p))).reduce(Bounds::with)
    };
    // The frame, or what the graphics take where they are to fill the marker's size themselves.
    let frame = if get(v, "respectFrame").is_some_and(|r| r.as_bool() == Some(false)) { ink().or(given) } else { given.or_else(ink) };
    let size = num_or(v, "size", 10.0).max(0.0);
    // Points alone have no size of their own.
    let frame = frame.unwrap_or(Bounds([-size / 2.0, -size / 2.0, size / 2.0, size / 2.0]));
    let height = if frame.height() > 0.0 { frame.height() } else { frame.width() };
    if !(height > 0.0 && size > 0.0) {
        return Vec::new();
    }
    let k = size / height;
    let [cx, cy] = frame.middle();
    let to = Affine::shift(-cx, -cy).then(Affine::scale(k, k)).then(anchor(v, frame.width() * k, frame.height() * k, ctx));
    let pen = if flag(v, "scaleSymbolsProportionally") { k } else { 1.0 };
    let mut out = Vec::new();
    // Unlike symbol layers, graphics are listed bottom first.
    for g in graphics.iter().take(MAX_PIECES) {
        if kind(g) != "CIMMarkerGraphic" {
            continue;
        }
        ctx.seen(g);
        let (Some(geometry), Some(symbol)) = (get(g, "geometry"), get(g, "symbol")) else { continue };
        out.extend(graphic(geometry, symbol, text(g, "textString"), pen, k, ctx, depth).into_iter().map(|p| p.moved(to, pen)));
        if out.len() > MAX_PIECES {
            ctx.dropped(LossCode::DroppedArcgisSymbol, "parts of markers of thousands of parts");
            out.truncate(MAX_PIECES);
            break;
        }
    }
    if let Some(c) = get(v, "clippingPath").filter(|c| kind(c) == "CIMClippingPath") {
        ctx.seen(c);
        // Its own frame, mostly, which cuts nothing.
        let by = get(c, "path").and_then(shape::path).and_then(|p| bounds(&p).map(|b| (b, rectangle(&p, b))));
        let within = |b: Bounds, all: Bounds| {
            let near = 0.01 * (b.width() + b.height());
            all.0[0] >= b.0[0] - near && all.0[1] >= b.0[1] - near && all.0[2] <= b.0[2] + near && all.0[3] <= b.0[3] + near
        };
        let kept = word(c, "clippingType", &["Intersect", "Subtract"], SYMBOL, ctx) != "Subtract";
        let whole = kept && by.is_some_and(|(b, upright)| upright && ink().is_none_or(|all| within(b, all)));
        if !whole {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "markers clipped to a shape, drawn whole");
        }
    }
    joined(out)
}

/// Whether a path is the upright rectangle `b` it takes.
fn rectangle(path: &Path, b: Bounds) -> bool {
    let near = 1e-6 * (b.width() + b.height());
    path.iter().all(|s| match s {
        Seg::Move([x, y]) | Seg::Line([x, y]) => {
            ((x - b.0[0]).abs() <= near || (x - b.0[2]).abs() <= near) && ((y - b.0[1]).abs() <= near || (y - b.0[3]).abs() <= near)
        }
        Seg::Close => true,
        _ => false,
    })
}

/// A shape's area and, next, its line as one piece: how graphics made from an SVG have them.
fn joined(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    for p in pieces {
        if let Piece::Ink { path, fill: None, pen: Some(pen), .. } = &p
            && let Some(Piece::Ink { path: under, pen: line @ None, .. }) = out.last_mut()
            && under == path
        {
            *line = Some(pen.clone());
            continue;
        }
        out.push(p);
    }
    out
}

/// What one of a vector marker's graphics draws, in its frame's units; `pen` and `k` are what its
/// lines and shapes are scaled by next.
fn graphic(geometry: &Value, v: &Value, words: &str, pen: f64, k: f64, ctx: &mut Ctx, depth: usize) -> Vec<Piece> {
    match kind(v) {
        "CIMPolygonSymbol" | "CIMLineSymbol" => match shape::path(geometry) {
            Some(path) => painted(&path, v, ctx),
            None => Vec::new(),
        },
        "CIMPointSymbol" => {
            let pieces = symbol(v, ctx, depth + 1);
            // A marker in a frame keeps its size, unless symbols scale with the frame.
            let own = pen / k;
            let at = shape::points(geometry);
            at.iter()
                .take(100)
                .flat_map(|[x, y]| {
                    let t = Affine::scale(own, own).then(Affine::shift(*x, *y));
                    pieces.iter().cloned().map(move |p| p.moved(t, 1.0))
                })
                .collect()
        }
        "CIMTextSymbol" => {
            let words = match word(v, "textCase", &["Normal", "LowerCase", "Allcaps"], SYMBOL, ctx) {
                "LowerCase" => words.trim().to_lowercase(),
                "Allcaps" => words.trim().to_uppercase(),
                _ => words.trim().to_owned(),
            };
            let Some([x, y]) = shape::points(geometry).first().copied().filter(|_| !words.is_empty()) else { return Vec::new() };
            ctx.seen(v);
            if words.chars().count() > MAX_WORDS || words.contains('\n') {
                ctx.dropped(LossCode::DroppedArcgisSymbol, "text of several lines or past 24 characters in markers");
                return Vec::new();
            }
            let size = num_or(v, "height", 10.0) * pen / k;
            let (fill, outline) = get(v, "symbol").map_or((None, None), |s| area_look(s, ctx));
            let fill = fill.unwrap_or(if outline.is_some() { Rgba::TRANSPARENT } else { Rgba::rgb(0, 0, 0) });
            let outline = outline.map(|p| (p.colour, p.width));
            // Placed by its middle: about a third of its size above its baseline.
            let up = match word(v, "verticalAlignment", &["Top", "Center", "Baseline", "Bottom"], SYMBOL, ctx) {
                "Top" => -0.5,
                "Center" => 0.0,
                _ => 0.35,
            };
            let across = match word(v, "horizontalAlignment", &["Left", "Center", "Right", "Justify"], SYMBOL, ctx) {
                "Left" => 0.5,
                "Right" => -0.5,
                _ => 0.0,
            };
            let font = styled(v);
            let whole: f64 = words.chars().map(advance).sum();
            if words.chars().nth(1).is_some() {
                ctx.approximated(LossCode::ApproximatedArcgisSymbol, "words in markers, their letters set at usual widths");
            }
            let angle = num_or(v, "angle", 0.0);
            let (sin, cos) = angle.to_radians().sin_cos();
            // Each letter by its middle, along the words' direction.
            let mut from = (across - 0.5) * whole;
            let letters = words.chars().map(|ch| {
                let wide = advance(ch);
                let (along, above) = ((from + wide / 2.0) * size, up * size);
                from += wide;
                let at = [x + along * cos - above * sin, y + along * sin + above * cos];
                (ch, at)
            });
            letters
                .filter(|(ch, _)| !ch.is_whitespace())
                .map(|(ch, at)| Piece::Glyph { glyph: Glyph::new(ch, &font), size, at, angle, colour: fill, outline })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// The longest text a marker draws, in characters.
const MAX_WORDS: usize = 24;

/// About how wide a letter of a sans face is, in ems.
fn advance(ch: char) -> f64 {
    match ch {
        'i' | 'j' | 'l' | 'I' | '\'' | '|' | '.' | ',' | ':' | ';' | '!' | ' ' => 0.28,
        'f' | 't' | 'r' | '(' | ')' | '-' | '/' => 0.34,
        'm' | 'M' | 'W' | '%' | '@' => 0.86,
        'w' | 'C' | 'D' | 'G' | 'H' | 'N' | 'O' | 'Q' | 'R' | 'U' => 0.73,
        'A'..='Z' => 0.65,
        '\0'..='\u{24F}' => 0.55,
        _ => 0.6 + 0.4 * f64::from(u8::from(u32::from(ch) >= 0x2E80)),
    }
}

/// `path` filled and lined as the polygon or line symbol `v` says, bottom first.
fn painted(path: &Path, v: &Value, ctx: &mut Ctx) -> Vec<Piece> {
    ctx.seen(v);
    let mut out: Vec<Piece> = Vec::new();
    let area = kind(v) == "CIMPolygonSymbol";
    for l in layers(v, ctx) {
        let fx = Effects::read(v, l, ctx);
        if fx.shifted() {
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "offsets, cuts and other effects within markers, not drawn");
        }
        match kind(l) {
            "CIMSolidFill" => {
                ctx.seen(l);
                let c = get(l, "color").and_then(|c| colour(c, ctx));
                if let Some(c) = c.filter(|c| area && c.a() > 0) {
                    out.push(Piece::Ink { path: path.clone(), wound: false, fill: Some(c), pen: None });
                }
            }
            "CIMSolidStroke" => {
                let Some(pen) = pen(l, &fx, ctx) else { continue };
                match out.last_mut() {
                    // The area's own outline.
                    Some(Piece::Ink { path: p, pen: line @ None, .. }) if p == path => *line = Some(pen),
                    _ => out.push(Piece::Ink { path: path.clone(), wound: false, fill: None, pen: Some(pen) }),
                }
            }
            "CIMGradientFill" | "CIMHatchFill" | "CIMPictureFill" => {
                if let Some(c) = flat(l, ctx).filter(|c| area && c.a() > 0) {
                    out.push(Piece::Ink { path: path.clone(), wound: false, fill: Some(c), pen: None });
                }
            }
            "CIMVectorMarker" | "CIMCharacterMarker" | "CIMPictureMarker" => {
                ctx.dropped(LossCode::DroppedArcgisSymbol, "markers along the lines of markers");
                ctx.seen(l);
            }
            _ => {}
        }
    }
    out
}

/// A patterned fill's colour overall, for what RustGIS fills with one.
pub(super) fn flat(l: &Value, ctx: &mut Ctx) -> Option<Rgba> {
    let note = |ctx: &mut Ctx| ctx.approximated(LossCode::ApproximatedArcgisSymbol, "patterns and gradients within markers, in one color");
    match kind(l) {
        "CIMGradientFill" => {
            ctx.seen(l);
            note(ctx);
            get(l, "colorRamp").and_then(|r| ramp(r, "", ctx)).map(|r| average(&r))
        }
        "CIMHatchFill" => {
            ctx.seen(l);
            note(ctx);
            let line = get(l, "lineSymbol")?;
            ctx.seen(line);
            let gap = num_or(l, "separation", 5.0).max(0.01);
            let mut shown = None;
            for s in layers(line, ctx) {
                if let Some(p) = pen(s, &Effects::default(), ctx) {
                    let share = (p.width / gap).clamp(0.0, 1.0);
                    shown = Some(p.colour.with_alpha((f64::from(p.colour.a()) * share).round() as u8));
                }
            }
            shown
        }
        "CIMPictureFill" => {
            ctx.seen(l);
            note(ctx);
            get(l, "tintColor").and_then(|c| colour(c, ctx))
        }
        _ => None,
    }
}

/// A solid stroke's pen; `None` for one that draws nothing.
pub(super) fn pen(l: &Value, fx: &Effects, ctx: &mut Ctx) -> Option<Pen> {
    if kind(l) != "CIMSolidStroke" {
        return None;
    }
    ctx.seen(l);
    let c = get(l, "color").and_then(|c| colour(c, ctx))?;
    let width = num_or(l, "width", 0.0);
    if c.a() == 0 || width <= 0.0 {
        return None;
    }
    let (cap, join) = ends(l, ctx);
    Some(Pen { colour: c, width, cap, join, miter: num_or(l, "miterLimit", 10.0).max(1.0), dash: fx.dash.clone() })
}

pub(super) fn ends(l: &Value, ctx: &mut Ctx) -> (LineCap, LineJoin) {
    let cap = match word(l, "capStyle", &["Butt", "Round", "Square"], SYMBOL, ctx) {
        "Butt" => LineCap::Butt,
        "Square" => LineCap::Square,
        _ => LineCap::Round,
    };
    let join = match word(l, "joinStyle", &["Bevel", "Round", "Miter"], SYMBOL, ctx) {
        "Bevel" => LineJoin::Bevel,
        "Miter" => LineJoin::Miter,
        _ => LineJoin::Round,
    };
    (cap, join)
}

/// The font `v` names, with its bold style.
fn styled(v: &Value) -> String {
    let (family, style) = (text(v, "fontFamilyName").trim(), text(v, "fontStyleName").to_lowercase());
    if !family.is_empty() && ["bold", "black", "heavy"].iter().any(|b| style.contains(b)) {
        format!("{family} Bold")
    } else {
        family.into()
    }
}

/// The most characters of absent fonts notes name each by its number.
const NAMED_CHARACTERS: usize = 8;

fn character(v: &Value, ctx: &mut Ctx) -> Vec<Piece> {
    let size = num_or(v, "size", 10.0).max(0.0);
    let code = num_or(v, "characterIndex", 0.0).clamp(0.0, 1_114_111.0) as u32;
    let font = text(v, "fontFamilyName");
    let (fill, outline) = get(v, "symbol").map_or((None, None), |s| area_look(s, ctx));
    let fill = fill.filter(|c| c.a() > 0);
    if fill.is_none() && outline.is_none() {
        return Vec::new();
    }
    let c = fill.unwrap_or(Rgba::TRANSPARENT);
    let to = Affine::scale(num_or(v, "scaleX", 1.0), 1.0).then(anchor(v, size, size, ctx));
    if !glyph::is_symbol_font(font, code) {
        let Some(ch) = char::from_u32(code) else { return Vec::new() };
        let glyph = Glyph { ink_middle: true, ..Glyph::new(ch, &styled(v)) };
        return vec![
            Piece::Glyph { glyph, size, at: [0.0, 0.0], angle: 0.0, colour: c, outline: outline.map(|p| (p.colour, p.width)) }
                .moved(anchor(v, size, size, ctx), 1.0),
        ];
    }
    let scaled = Affine::scale(size, size).then(to);
    let found = ctx.glyphs.map_or(FontGlyph::NotInstalled, |find| find(font, styled(v).ends_with(" Bold"), code));
    let why = match found {
        FontGlyph::Drawn(shape) if shape.is_empty() => return Vec::new(),
        FontGlyph::Drawn(shape) => return vec![Piece::Ink { path: moved(&shape, scaled), wound: true, fill, pen: outline }],
        FontGlyph::NotInstalled => "which isn't installed here (install it and import again)",
        FontGlyph::NoCharacter => "whose copy installed here lacks that",
        FontGlyph::OutOfReach => "which the browser can't read even where it is installed (the desktop app can)",
    };
    let (parts, known) = glyph::shape(font, code);
    // (One whose shape isn't known is named by its number, to be looked up in the font's table.)
    let how = if known { "plain shapes like them" } else { "circles" };
    let font: String = font.chars().take(40).collect();
    let of = |which: &str| format!("{which} of the font {font:?}, {why}, drawn as {how}");
    let named = of(&format!("character {code}"));
    let text = if known {
        of("characters")
    } else {
        // A document that goes through a whole font names the first few.
        let others: HashSet<&str> = ctx.report.notes.iter().map(|n| n.text.as_str()).filter(|t| t.starts_with("character ")).collect();
        if others.len() < NAMED_CHARACTERS || others.contains(named.as_str()) { named } else { of("other characters") }
    };
    ctx.approximated(LossCode::ApproximatedArcgisSymbol, text);
    parts
        .into_iter()
        .flat_map(|p| match p {
            glyph::Part::Fill(p) => vec![Piece::Ink { path: moved(&p, scaled), wound: false, fill, pen: outline.clone() }],
            glyph::Part::Line(p, w) => {
                let path = moved(&p, scaled);
                let line = |colour: Rgba, width: f64| Piece::Ink {
                    path: path.clone(),
                    wound: false,
                    fill: None,
                    pen: Some(Pen { colour, width, cap: LineCap::Butt, join: LineJoin::Miter, miter: 4.0, dash: Vec::new() }),
                };
                // Its outline reaches out from both its edges.
                let under = outline.as_ref().map(|o| line(o.colour, w * size + o.width));
                let own = w * size - outline.as_ref().map_or(0.0, |o| o.width);
                under.into_iter().chain(fill.filter(|_| own > 0.0).map(|c| line(c, own))).collect()
            }
        })
        .collect()
}

fn picture(v: &Value, ctx: &mut Ctx) -> Vec<Piece> {
    let height = num_or(v, "size", 10.0).max(0.0);
    let Some((picture, aspect)) = image::read(v, ctx) else { return Vec::new() };
    let width = height / aspect;
    let stretched = num(v, "scaleX").unwrap_or(1.0);
    if (stretched - 1.0).abs() > 0.01 {
        ctx.approximated(LossCode::ApproximatedArcgisSymbol, "stretched marker pictures, drawn in proportion");
    }
    vec![Piece::Image { picture, width, aspect, at: [0.0, 0.0], angle: 0.0 }.moved(anchor(v, width, height, ctx), 1.0)]
}

/// `pieces` as few marks as draw them, bottom first. Areas and lines are one mark, about the
/// point itself.
pub(super) fn marks(pieces: &[Piece], ctx: &mut Ctx) -> Vec<Mark> {
    let mut out = Vec::new();
    let mut inks: Vec<Ink> = Vec::new();
    for p in pieces {
        match p {
            Piece::Ink { path, wound, fill, pen } => inks.push((path, *wound, *fill, pen.as_ref())),
            Piece::Glyph { glyph, size, at, angle, colour, outline } => {
                out.extend(drawing(&std::mem::take(&mut inks), ctx));
                out.push(Mark {
                    marker: Marker::Char(*glyph),
                    size: points(*size),
                    fill: *colour,
                    outline: outline.map(|(c, w)| (c, points(w))),
                    offset: before(*at, *angle),
                    angle: clockwise(*angle),
                });
            }
            Piece::Image { picture, width, at, angle, .. } => {
                out.extend(drawing(&std::mem::take(&mut inks), ctx));
                out.push(Mark {
                    marker: Marker::Picture(*picture),
                    size: points(*width),
                    fill: Rgba::rgb(0, 0, 0),
                    outline: None,
                    offset: before(*at, *angle),
                    angle: clockwise(*angle),
                });
            }
        }
    }
    out.extend(drawing(&inks, ctx));
    for m in &mut out {
        if m.size > MAX_LINE_MARKER_SIZE {
            m.size = MAX_LINE_MARKER_SIZE;
            ctx.approximated(LossCode::ApproximatedArcgisSymbol, "markers past RustGIS's largest (150 ArcGIS points), drawn at it");
        }
    }
    out
}

pub(super) fn points(v: f64) -> f32 {
    (v * PT) as f32
}

fn clockwise(angle: f64) -> f32 {
    let a = (-angle).rem_euclid(360.0) as f32;
    if a >= 359.9999 { 0.0 } else { a }
}

/// Where a mark turned `angle` degrees (anticlockwise) is before the turn, for it to end up `at`:
/// RustGIS turns a mark's offset with it.
fn before(at: [f64; 2], angle: f64) -> [f32; 2] {
    let [x, y] = Affine::turn(-angle).on(at);
    let tidy = |v: f64| if v.abs() < 1e-6 { 0.0 } else { points(v) };
    [tidy(x), tidy(-y)]
}

/// A [`Piece::Ink`]'s parts.
type Ink<'a> = (&'a Path, bool, Option<Rgba>, Option<&'a Pen>);

/// Areas and lines as one mark about the point.
fn drawing(inks: &[Ink], ctx: &mut Ctx) -> Option<Mark> {
    if let [(path, _, fill, pen)] = inks
        && let Some(mark) = plain(path, *fill, *pen)
    {
        return Some(mark);
    }
    let reach = inks
        .iter()
        .filter_map(|(path, wound, _, pen)| Piece::Ink { path: path.to_vec(), wound: *wound, fill: None, pen: pen.cloned() }.reach())
        .reduce(Bounds::with)?;
    // As far each way from the point, so the picture's middle is the point.
    let half = |a: f64, b: f64| (a.abs().max(b.abs()) + 0.1).max(0.25);
    let (w, h) = (half(reach.0[0], reach.0[2]), half(reach.0[1], reach.0[3]));
    // Not far from square, so that neither side is lost in a picture of whole pixels.
    let (w, h) = (w.max(h / 32.0), h.max(w / 32.0));
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{0:.4}" height="{1:.4}" viewBox="{2:.4} {3:.4} {0:.4} {1:.4}">"#,
        2.0 * w,
        2.0 * h,
        -w,
        -h
    );
    let paint = |c: Rgba, what: &str| {
        let a = if c.a() == 255 { String::new() } else { format!(r#" {what}-opacity="{:.4}""#, f64::from(c.a()) / 255.0) };
        format!(r##" {what}="#{:02x}{:02x}{:02x}"{a}"##, c.r(), c.g(), c.b())
    };
    for (path, wound, fill, pen) in inks {
        s.push_str(if *wound { r#"<path d=""# } else { r#"<path fill-rule="evenodd" d=""# });
        s.push_str(&svg(path));
        s.push('"');
        s.push_str(&fill.map_or_else(|| r#" fill="none""#.to_string(), |c| paint(c, "fill")));
        if let Some(p) = pen {
            s.push_str(&paint(p.colour, "stroke"));
            let cap = match p.cap {
                LineCap::Butt => "butt",
                LineCap::Round => "round",
                LineCap::Square => "square",
            };
            let join = match p.join {
                LineJoin::Miter => "miter",
                LineJoin::Round => "round",
                LineJoin::Bevel => "bevel",
            };
            s.push_str(&format!(
                r#" stroke-width="{:.4}" stroke-linecap="{cap}" stroke-linejoin="{join}" stroke-miterlimit="{:.2}""#,
                p.width, p.miter
            ));
            if !p.dash.is_empty() {
                let steps: Vec<String> = p.dash.iter().map(|d| format!("{d:.4}")).collect();
                s.push_str(&format!(r#" stroke-dasharray="{}""#, steps.join(" ")));
            }
        }
        s.push_str("/>");
    }
    s.push_str("</svg>");
    let data = base64::engine::general_purpose::STANDARD.encode(s);
    let first = inks.iter().find_map(|(_, _, fill, pen)| fill.or(pen.map(|p| p.colour))).unwrap_or(Rgba::rgb(0, 0, 0));
    let picture = match Picture::kept(&data) {
        Some(p) => Some(p),
        None => image::keep(&data, ctx).map(|(p, _)| p),
    };
    let size = points(2.0 * w);
    let Some(picture) = picture else {
        ctx.lost(
            NoteKind::Approximated,
            LossCode::ApproximatedArcgisSymbol,
            "vector markers RustGIS can't keep a picture of, drawn as circles",
        );
        return Some(Mark { marker: Marker::Circle, size, fill: first, outline: None, offset: [0.0; 2], angle: 0.0 });
    };
    Some(Mark { marker: Marker::Picture(picture), size, fill: first, outline: None, offset: [0.0; 2], angle: 0.0 })
}

/// A circle or upright square about the point, filled and lined, as RustGIS's own marker.
fn plain(path: &Path, fill: Option<Rgba>, pen: Option<&Pen>) -> Option<Mark> {
    if pen.is_some_and(|p| !p.dash.is_empty()) {
        return None;
    }
    let (marker, middle, size) = if let Some((c, d)) = circle(path) {
        (Marker::Circle, c, d)
    } else if let Some((c, side)) = square(path) {
        // RustGIS rounds a marker's outline: with a wide one of another join, that shows.
        if pen.is_some_and(|p| p.join != LineJoin::Round && p.width > 0.75) {
            return None;
        }
        (Marker::Square, c, side / 0.9)
    } else {
        return None;
    };
    let near = middle.iter().all(|m| m.abs() < 1e-3 * size.max(1.0));
    // (A marker is at least a point across.)
    (near && size * PT >= 1.0).then(|| Mark {
        marker,
        size: points(size),
        fill: fill.unwrap_or(Rgba::TRANSPARENT),
        outline: pen.map(|p| (p.colour, points(p.width))),
        offset: [0.0; 2],
        angle: 0.0,
    })
}
