//! Marker geometry in CIM v2/v3, https://github.com/Esri/cim-spec.
//! Only recognize shapes RustGIS can save. No vendor font or glyph mappings.
use super::{Coverage, Item, check};
use crate::symbology::{Glyph, MAX_PICTURE_BYTES, Marker, Picture};
use rustgis_data::loss::LossCode::{ApproximatedArcgisSymbol as APPROX, DroppedArcgisSymbol as DROP};

pub(super) fn character(layer: Item<'_>, c: &mut Coverage<'_>) -> Option<Marker> {
    let code = layer.get("characterIndex").num()?;
    if code.fract() != 0. || !(1. ..=0x10ffff as f64).contains(&code) {
        return None;
    }
    let ch = char::from_u32(code as u32).filter(|ch| !ch.is_control() && !ch.is_whitespace())?;
    let family = layer.get("fontFamilyName").text();
    let glyph = Glyph::new(ch, family);
    if glyph.font.as_str() != family || (!family.is_empty() && !(c.resources.font)(family)) {
        c.lost(APPROX, "fontFamilyName");
    }
    if !matches!(layer.get("fontStyleName").text(), "" | "Regular") {
        c.lost(APPROX, "fontStyleName");
    }
    if layer.get("scaleX").num().is_some_and(|x| x != 1.) {
        c.lost(APPROX, "scaleX");
    }
    Some(Marker::Char(glyph))
}

/// The engine checks decoding, dimensions and the run's pixel budget.
/// Do not dereference file paths or network addresses from the document.
pub(super) fn picture(layer: Item<'_>, c: &mut Coverage<'_>) -> Option<(Marker, f32)> {
    let url = layer.get("url").text();
    let data = if let Some((prefix, data)) = url.split_once(',') {
        if !prefix.starts_with("data:image/") || !prefix.ends_with(";base64") {
            return None;
        }
        data
    } else {
        url
    };
    if data.is_empty() || data.len() > MAX_PICTURE_BYTES {
        return None;
    }
    let b64: String = data.chars().filter(|v| !v.is_ascii_whitespace()).collect();
    let aspect = (c.resources.image)(&b64).filter(|a| a.is_finite() && *a > 0.)?;
    let pic = Picture::new(&b64);
    if pic.is_default() {
        return None;
    }
    Some((Marker::Picture(pic), aspect))
}

type Point = (f64, f64);

fn point(v: Item<'_>) -> Option<Point> {
    let coords = v.children();
    let [(_, x), (_, y)] = coords.as_slice() else { return None };
    Some((x.num()?, y.num()?))
}

// Vertex sets derived from the unit square, its edge midpoints and the
// regular polygons on the unit circle. Reject self-crossing permutations
// by testing traversal order in both directions from every starting corner.
fn aligned(points: &[Point], template: &[Point]) -> bool {
    if points.len() != template.len() {
        return false;
    }
    (0..points.len()).any(|start| {
        let matches = |((x, y), (a, b)): (&Point, &Point)| (x - a).abs() < 1e-5 && (y - b).abs() < 1e-5;
        let path = template.iter().cycle().skip(start);
        points.iter().zip(path.clone()).all(matches) || points.iter().rev().zip(path).all(matches)
    })
}

fn recognize(points: &mut [Point]) -> Option<Marker> {
    let &(x, y) = points.first()?;
    let (l, b, r, t) = points.iter().fold((x, y, x, y), |(l, b, r, t), &(x, y)| (l.min(x), b.min(y), r.max(x), t.max(y)));
    if points.len() == 10 {
        // RustGIS render::marker polygon uses alternating radii 1.2 and 0.5.
        let center = points.iter().fold((0., 0.), |(x, y), p| (x + p.0 / 10., y + p.1 / 10.));
        let radius = points.iter().map(|p| (p.0 - center.0).hypot(p.1 - center.1)).fold(0., f64::max);
        if !radius.is_finite() || radius <= 0. {
            return None;
        }
        for p in points.iter_mut() {
            *p = ((p.0 - center.0) / radius, (p.1 - center.1) / radius);
        }
        let star: [Point; 10] = std::array::from_fn(|i| {
            let angle = i as f64 * std::f64::consts::PI / 5.;
            let r = if i % 2 == 0 { 1. } else { 0.5 / 1.2 };
            (r * angle.sin(), r * angle.cos())
        });
        return aligned(points, &star).then_some(Marker::Star);
    }
    let side = r - l;
    if !side.is_finite() || side <= 0. || ((t - b) / side - 1.).abs() > 1e-5 {
        return None;
    }
    for p in points.iter_mut() {
        *p = (2. * (p.0 - l) / side - 1., 2. * (p.1 - b) / side - 1.);
    }
    if aligned(points, &[(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)]) {
        Some(Marker::Square)
    } else if aligned(points, &[(0., -1.), (1., 0.), (0., 1.), (-1., 0.)]) {
        Some(Marker::Diamond)
    } else if aligned(points, &[(-1., -1.), (1., -1.), (0., 1.)]) {
        Some(Marker::Triangle)
    } else {
        None
    }
}

/// Never return a prefix of an arbitrary path. Retain at most eleven
/// vertices for shape recognition and charge every discarded path segment
/// and multipoint coordinate, even after recognition is impossible.
pub(super) fn geometry(shape: Item<'_>, c: &mut Coverage<'_>) -> Result<Marker, String> {
    let mut vertices = Vec::new();
    let mut segments = 0usize;
    let mut parts = 0;
    let mut ring = true;
    for key in ["rings", "curveRings", "paths", "curvePaths"] {
        for part in shape.list(key) {
            check()?;
            parts += 1;
            let coords = part.children();
            segments += coords.len().saturating_sub(1);
            ring &= key == "rings" && parts == 1 && coords.len() <= 11;
            if ring {
                for (_, v) in coords {
                    if let Some(p) = point(v) {
                        vertices.push(p)
                    } else {
                        ring = false;
                        break;
                    }
                }
            }
        }
    }
    let points = shape.list("points").len();
    if ring && vertices.len() >= 4 && vertices.first() == vertices.last() && points == 0 {
        vertices.pop();
        if let Some(marker) = recognize(&mut vertices) {
            c.rest(shape, &["rings"]);
            return Ok(marker);
        }
    }
    for (n, what) in [(segments, "marker path segment"), (points, "marker point")] {
        for i in 0..n {
            if i % 256 == 0 {
                check()?
            }
            c.lost(DROP, what);
        }
    }
    c.lost(APPROX, "marker geometry");
    Ok(Marker::Circle)
}
