//! CIM renderer and symbol layers, in display points (96 pixels per 72 points).
use super::{Coverage, Item, TOO_LARGE, check};
use crate::{
    Ramp, Rgba,
    fills::{FillLayer, FillPattern, MAX_FILLS, MAX_PATTERN_OFFSET, PATTERN_SPACING},
    symbology::{ClassMethod, MAX_MARKER_SIZE, MAX_STROKE_WIDTH, Marker, OPEN_BELOW, Renderer, Symbol},
    symbology::{Dash, LineStroke, MAX_DASH_STEPS, MAX_STROKE_OFFSET, MAX_STROKES},
};
use rustgis_data::loss::LossCode::{ApproximatedArcgisSymbol as APPROX, DroppedArcgisExpression as EXPR, DroppedArcgisSymbol as DROP};
use std::collections::{BTreeMap, BTreeSet};

fn clear() -> Symbol {
    Symbol { fill: Rgba::TRANSPARENT, stroke: Rgba::TRANSPARENT, stroke_width: 0., size: 7., marker: Marker::Circle }
}

// Class switches affect clustering and displacement only. Ordinary layers
// draw the symbol itself, so a hidden class must also have transparent ink.
fn visible_symbol(s: Symbol, visible: bool, c: &mut Coverage<'_>) -> Symbol {
    if !visible && matches!(s.marker, Marker::Picture(_)) {
        c.lost(APPROX, "hidden picture");
        return clear();
    }
    if visible || (s.fill.a() == 0 && s.stroke.a() == 0) {
        return s;
    }
    c.lost(APPROX, "visible");
    let hidden = |ink: Rgba| Rgba::new(ink.r(), ink.g(), ink.b(), 0);
    Symbol { fill: hidden(s.fill), stroke: hidden(s.stroke), ..s }
}

// CIE 1976 L*a*b* inverse (ISO/CIE 11664-4), Bradford D50 to D65
// and IEC 61966-2-1 sRGB transfer. Assume ICC PCS D50 for untagged
// Lab, consistent with the ICC colour spaces in CIM libraries. Matrix
// combines adaptation and XYZ to linear sRGB (CSS Color 4, conversion).
fn lab(l: f64, a: f64, b: f64) -> [f64; 3] {
    let inverse = |t: f64| if t > 6. / 29. { t.powi(3) } else { 3. * (6. / 29.) * (6. / 29.) * (t - 4. / 29.) };
    let fy = (l + 16.) / 116.;
    let x = 0.96422 * inverse(fy + a / 500.);
    let y = inverse(fy);
    let z = 0.82521 * inverse(fy - b / 200.);
    [
        3.1338561 * x - 1.6168667 * y - 0.4906146 * z,
        -0.9787684 * x + 1.9161415 * y + 0.0334540 * z,
        0.0719453 * x - 0.2289914 * y + 1.4052427 * z,
    ]
    .map(|u| 255. * if u <= 0.0031308 { 12.92 * u } else { 1.055 * u.powf(1. / 2.4) - 0.055 })
}

// CIM v2/v3 Color.values uses byte grey/RGB, degrees for hue and percentages
// for saturation, value, ink and opacity. HSV is the hexcone in A. R. Smith,
// "Color Gamut Transform Pairs" (SIGGRAPH 1978). For unprofiled CMYK use
// W3C CSS Color 5, "Naively converting CMYK to RGB". Grey replicates its
// intensity in each channel as in PNG (ISO/IEC 15948, greyscale expansion).
pub(super) fn colour(v: Item<'_>, c: &mut Coverage<'_>) -> Rgba {
    let values = v.list("values");
    let mut changed = false;
    let mut read = |index: usize, max: f64, default: f64| {
        let Some(n) = values.get(index).and_then(|item| item.num()) else {
            changed = true;
            return default;
        };
        changed |= !(0. ..=max).contains(&n);
        n.clamp(0., max)
    };
    let (rgb, channels) = match v.kind() {
        "CIMRGBColor" | "Color" | "" => ([read(0, 255., 96.), read(1, 255., 96.), read(2, 255., 96.)], 3),
        "CIMLABColor" => {
            let channel = |i: usize| values.get(i).and_then(|v| v.num());
            let (Some(a), Some(b)) = (channel(1), channel(2)) else {
                c.lost(APPROX, "color");
                return Rgba::rgb(96, 96, 96);
            };
            (lab(read(0, 100., 50.), a, b), 3)
        }
        "CIMGrayColor" => ([read(0, 255., 96.); 3], 1),
        "CIMCMYKColor" => {
            let light = 1. - read(3, 100., 0.) / 100.;
            ([0, 1, 2].map(|i| 255. * (1. - read(i, 100., 0.) / 100.) * light), 4)
        }
        "CIMHSVColor" => {
            let h = read(0, 360., 0.) / 60.;
            let s = read(1, 100., 0.) / 100.;
            let high = 255. * read(2, 100., 0.) / 100.;
            let low = high * (1. - s);
            let middle = low + (high - low) * (1. - (h % 2. - 1.).abs());
            let rgb = match h as u8 {
                1 => [middle, high, low],
                2 => [low, high, middle],
                3 => [low, middle, high],
                4 => [middle, low, high],
                5 => [high, low, middle],
                _ => [high, middle, low],
            };
            (rgb, 3)
        }
        _ => {
            c.lost(APPROX, "color");
            c.rest(v, &["values"]);
            return Rgba::rgb(96, 96, 96);
        }
    };
    let alpha = if values.len() > channels { read(channels, 100., 100.) } else { 100. };
    if changed || rgb.iter().any(|x| !(-0.0001..=255.0001).contains(x)) || values.len() > channels + 1 {
        c.lost(APPROX, "color");
    }
    c.rest(v, &["values"]);
    let [r, g, b] = rgb.map(|n| n.round() as u8);
    Rgba::new(r, g, b, (alpha * 255. / 100.).round() as u8)
}

fn size(v: Item<'_>, key: &str, max: f32, c: &mut Coverage<'_>) -> f32 {
    let n = v.get(key).num().unwrap_or(1.) * 4. / 3.;
    let kept = n.clamp(0., max as f64);
    if kept != n {
        c.lost(APPROX, key)
    }
    kept as f32
}

#[derive(Default)]
struct Stack {
    strokes: Vec<LineStroke>,
    fills: Vec<FillLayer>,
}

// Sign follows the candidate stroke reader (f8f21f8f7, cim/symbol.rs):
// assume positive CIM offsets are left, versus right in RustGIS. The
// published CIM property table does not specify the side.
fn offset(effect: Item<'_>, c: &mut Coverage<'_>) -> f64 {
    let amount = effect.get("offset");
    let Some(n) = amount.num() else {
        if amount.present() {
            c.lost(DROP, "offset");
        }
        return 0.;
    };
    if n == 0. {
        return 0.;
    }
    c.rest(effect, &["offset", "method", "option", "primitiveName"]);
    if !matches!(effect.get("method").text(), "" | "Mitered") {
        c.lost(APPROX, "offset method");
    }
    if !matches!(effect.get("option").text(), "" | "Fast") {
        c.lost(APPROX, "offset option");
    }
    -n * (4. / 3.)
}

// Read symbol-wide effects once even if many strokes share them.
fn symbol_offset(v: Item<'_>, line: bool, c: &mut Coverage<'_>) -> Result<f64, String> {
    c.rest(v, &["symbolLayers", "effects"]);
    let mut total = 0.;
    for effect in v.list("effects") {
        check()?;
        if effect.kind() == "CIMGeometricEffectOffset" && line {
            total += offset(effect, c);
        } else if effect.kind() != "CIMGeometricEffectOffset" || effect.get("offset").num() != Some(0.) {
            c.lost(DROP, effect.kind());
        }
    }
    Ok(total)
}

// A hatch is a line symbol repeated across the polygon. Project its
// translation onto the normal pointing down for a horizontal hatch.
fn hatch(layer: Item<'_>, stack: &mut Stack, c: &mut Coverage<'_>) -> Result<Option<Rgba>, String> {
    c.rest(layer, &["enable", "lineSymbol", "rotation", "separation", "offsetX", "offsetY"]);
    let line = layer.get("lineSymbol");
    if !matches!(line.kind(), "CIMLineSymbol" | "LineSymbol" | "") {
        c.lost(DROP, "hatch line symbol");
        return Ok(None);
    }
    let mut number = |key, fallback| {
        let v = layer.get(key);
        if v.present() && v.num().is_none() {
            c.lost(APPROX, key);
        }
        v.num().unwrap_or(fallback)
    };
    let angle = number("rotation", 0.).rem_euclid(360.);
    let (sin, cos) = angle.to_radians().sin_cos();
    let across = (number("offsetX", 0.) * sin - number("offsetY", 0.) * cos) * (4. / 3.);
    let spacing = (number("separation", 5.) * (4. / 3.)) as f32;
    let shift = symbol_offset(line, true, c)?;
    let mut ink = None;
    let parts = line.list("symbolLayers");
    if parts.is_empty() {
        c.lost(DROP, "hatch line symbol");
    }
    for part in parts {
        check()?;
        if !part.get("enable").enabled() {
            continue;
        }
        if part.kind() != "CIMSolidStroke" || stack.fills.len() >= MAX_FILLS {
            c.lost(DROP, part.kind());
            continue;
        }
        let st = stroke(part, shift, c)?;
        if st.dash.is_some() {
            c.lost(APPROX, "hatch dash");
        }
        let offset = across as f32 + st.offset;
        if !PATTERN_SPACING.contains(&spacing) && ink.is_none() {
            c.lost(APPROX, "separation");
        }
        if !(-MAX_PATTERN_OFFSET..=MAX_PATTERN_OFFSET).contains(&offset) {
            c.lost(APPROX, "hatch offset");
        }
        let pattern = FillPattern::Hatch { angle: (angle as f32).rem_euclid(360.), spacing, width: st.width.unwrap_or(1.), offset };
        stack.fills.push(FillLayer { color: st.color, pattern, level: None }.clamped());
        ink = ink.or(st.color);
    }
    Ok(ink)
}

fn stroke(layer: Item<'_>, mut shift: f64, c: &mut Coverage<'_>) -> Result<LineStroke, String> {
    c.rest(layer, &["enable", "color", "width", "effects"]);
    let mut stroke = LineStroke {
        color: Some(colour(layer.get("color"), c)),
        width: Some(size(layer, "width", MAX_STROKE_WIDTH, c)),
        ..Default::default()
    };
    for effect in layer.list("effects") {
        check()?;
        if effect.kind() == "CIMGeometricEffectOffset" {
            shift += offset(effect, c);
            continue;
        }
        if effect.kind() != "CIMGeometricEffectDashes" || stroke.dash.is_some() {
            c.lost(DROP, effect.kind());
            continue;
        }
        c.rest(effect, &["dashTemplate"]);
        let steps = effect.list("dashTemplate");
        if steps.len() <= MAX_DASH_STEPS {
            let values: Option<Vec<_>> = steps.iter().map(|v| v.num().map(|n| (n * 4. / 3.) as f32)).collect();
            stroke.dash = values.as_deref().and_then(Dash::new);
        }
        if stroke.dash.is_none() {
            c.lost(DROP, "dashTemplate");
        }
    }
    if !shift.is_finite() {
        c.lost(DROP, "offset");
    } else {
        let limit = f64::from(MAX_STROKE_OFFSET);
        if shift.abs() > limit {
            c.lost(APPROX, "offset");
        }
        stroke.offset = shift.clamp(-limit, limit) as f32;
    }
    Ok(stroke)
}

fn marker_ink(inner: Item<'_>, s: &mut Symbol, c: &mut Coverage<'_>) -> Result<(), String> {
    c.rest(inner, &["symbolLayers"]);
    let mut used = BTreeSet::new();
    let mut ink = false;
    for part in inner.list("symbolLayers") {
        check()?;
        if !part.get("enable").enabled() {
            continue;
        }
        if !used.insert(part.kind()) {
            c.lost(DROP, part.kind());
            continue;
        }
        match part.kind() {
            "CIMSolidFill" => {
                c.rest(part, &["color", "enable"]);
                s.fill = colour(part.get("color"), c);
            }
            "CIMSolidStroke" => {
                c.rest(part, &["color", "enable", "width"]);
                s.stroke = colour(part.get("color"), c);
                s.stroke_width = size(part, "width", MAX_STROKE_WIDTH, c);
            }
            _ => {
                c.lost(DROP, part.kind());
                continue;
            }
        }
        ink = true;
    }
    if !ink {
        c.lost(APPROX, "marker fill");
        s.fill = Rgba::rgb(96, 96, 96);
    }
    Ok(())
}

fn symbol(reference: Item<'_>, c: &mut Coverage<'_>) -> Result<Option<(Symbol, Stack)>, String> {
    let v = reference.get("symbol");
    if v.present() {
        c.rest(reference, &["symbol"])
    }
    let v = if v.present() { v } else { reference };
    let mut s = clear();
    let line = v.kind() == "CIMLineSymbol";
    let polygon = v.kind() == "CIMPolygonSymbol";
    if line || polygon {
        s.size = 0.;
    }
    let shift = symbol_offset(v, line, c)?;
    let mut stack = Stack::default();
    let mut painted = false;
    let mut marker = false;
    let mut outline = false;
    let mut fill = false;
    let mut active = false;
    for layer in v.list("symbolLayers") {
        check()?;
        if !layer.get("enable").enabled() {
            continue;
        }
        active = true;
        let kind = layer.kind();
        match kind {
            "CIMHatchFill" if polygon && stack.fills.len() < MAX_FILLS => {
                let Some(color) = hatch(layer, &mut stack, c)? else { continue };
                if !fill {
                    s.fill = color;
                }
                fill = true;
            }
            "CIMSolidFill" if !fill || (polygon && stack.fills.len() < MAX_FILLS) => {
                c.rest(layer, &["enable", "color"]);
                let color = colour(layer.get("color"), c);
                if !fill {
                    s.fill = color;
                }
                if polygon {
                    stack.fills.push(FillLayer { color: Some(color), ..Default::default() });
                }
                fill = true;
            }
            "CIMSolidStroke" if !outline || (line && stack.strokes.len() < MAX_STROKES) => {
                let st = stroke(layer, shift, c)?;
                if !outline {
                    (s.stroke, s.stroke_width) = st.resolve(&s);
                }
                if line {
                    stack.strokes.push(st);
                } else {
                    if st.offset != 0. {
                        c.lost(DROP, "outline offset");
                    }
                    if st.dash.is_some() {
                        c.lost(DROP, "outline dash");
                    }
                    if fill && polygon {
                        c.lost(APPROX, "outline order");
                    }
                }
                outline = true;
            }
            "CIMVectorMarker" if !marker && !line && !polygon => {
                c.rest(layer, &["enable", "size", "markerGraphics"]);
                s.size = size(layer, "size", MAX_MARKER_SIZE, c);
                let graphics = layer.list("markerGraphics");
                if let Some(g) = graphics.first() {
                    c.rest(*g, &["symbol", "geometry"]);
                    let shape = g.get("geometry");
                    if shape.present() {
                        s.marker = super::markers::geometry(shape, c)?;
                    }
                    marker_ink(g.get("symbol"), &mut s, c)?;
                } else {
                    c.lost(APPROX, "empty vector marker");
                    s.fill = Rgba::rgb(96, 96, 96);
                }
                for _ in graphics.iter().skip(1) {
                    check()?;
                    c.lost(DROP, "markerGraphic");
                }
                marker = true;
            }
            "CIMCharacterMarker" if !marker && !line && !polygon => {
                c.rest(layer, &["enable", "size", "characterIndex", "fontFamilyName", "fontStyleName", "symbol", "scaleX"]);
                let Some(glyph) = super::markers::character(layer, c) else {
                    c.lost(DROP, kind);
                    continue;
                };
                s.marker = glyph;
                s.size = size(layer, "size", MAX_MARKER_SIZE, c);
                marker_ink(layer.get("symbol"), &mut s, c)?;
                marker = true;
            }
            "CIMPictureMarker" if !marker && !line && !polygon => {
                c.rest(layer, &["enable", "size", "url"]);
                let Some((picture, aspect)) = super::markers::picture(layer, c) else {
                    c.lost(DROP, kind);
                    continue;
                };
                s.marker = picture;
                let width = size(layer, "size", MAX_MARKER_SIZE, c) / aspect;
                if width > MAX_MARKER_SIZE {
                    c.lost(APPROX, "picture width");
                }
                s.size = width.min(MAX_MARKER_SIZE);
                marker = true;
            }
            _ => {
                c.lost(DROP, kind);
                continue;
            }
        }
        painted = true;
    }
    if !active {
        c.lost(DROP, "symbol");
    }
    // CIM lists the top ink first. RustGIS paints from bottom to top.
    stack.strokes.reverse();
    stack.fills.reverse();
    if stack.strokes.len() == 1 && stack.strokes.first().is_some_and(|s| s.dash.is_none() && s.offset == 0.) {
        stack.strokes.clear();
    }
    if stack.fills.len() == 1 && stack.fills.first().is_some_and(|f| f.pattern == FillPattern::Solid) {
        stack.fills.clear();
    }
    Ok(painted.then_some((s, stack)))
}

// Only a sequence of field references and quoted literals separated by +.
// Construct a new expression from quoted atoms, never evaluate source text.
pub(super) fn expression(text: &str) -> Option<(String, Option<String>)> {
    if text.len() > 2048 {
        return None;
    }
    let mut args = Vec::new();
    let mut field = None;
    let mut rest = text.trim();
    loop {
        if args.len() >= 32 {
            return None;
        }
        if let Some(f) = rest.strip_prefix("$feature") {
            let (name, tail) = if let Some(id) = f.strip_prefix('.') {
                let end = id.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(id.len());
                (id.get(..end)?, id.get(end..)?)
            } else {
                let inner = f.strip_prefix('[')?;
                let (name, tail) = literal(inner)?;
                (name, tail.strip_prefix(']')?)
            };
            if name.is_empty() {
                return None;
            }
            field = Some(name.to_string());
            args.push(format!("to_string(\"{}\")", name.replace('"', "\"\"")));
            rest = tail;
        } else {
            let (s, tail) = literal(rest)?;
            args.push(format!("'{}'", s.replace('\'', "''")));
            rest = tail;
        }
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix('+')?.trim_start();
    }
    let field = field?;
    if args.len() == 1 { Some((field, None)) } else { Some((String::new(), Some(format!("concat({})", args.join(", "))))) }
}

fn literal(s: &str) -> Option<(&str, &str)> {
    let q = s.chars().next().filter(|q| matches!(q, '\'' | '"'))?;
    let (body, rest) = s.strip_prefix(q)?.split_once(q)?;
    (!body.contains('\\')).then_some((body, rest))
}

pub(super) fn single(v: Item<'_>, c: &mut Coverage<'_>, style: &mut super::Style) -> Result<Option<Renderer>, String> {
    Ok(symbol(v, c)?.map(|(s, stack)| {
        if !stack.strokes.is_empty() {
            style.line_strokes = Some(stack.strokes);
        }
        if !stack.fills.is_empty() {
            style.fill_layers = Some(stack.fills);
        }
        Renderer::Single(s)
    }))
}

pub(super) fn read(v: Item<'_>, c: &mut Coverage<'_>, style: &mut super::Style) -> Result<Option<Renderer>, String> {
    if !v.present() {
        return Ok(None);
    }
    match v.kind() {
        "CIMSimpleRenderer" => {
            c.rest(v, &["symbol"]);
            single(v.get("symbol"), c, style)
        }
        "CIMUniqueValueRenderer" => unique(v, c),
        "CIMClassBreaksRenderer" => graduated(v, c),
        _ => {
            c.lost(DROP, v.kind());
            c.rest(v, &[]);
            Ok(None)
        }
    }
}

fn unique(v: Item<'_>, c: &mut Coverage<'_>) -> Result<Option<Renderer>, String> {
    c.rest(v, &["fields", "groups", "valueExpressionInfo", "defaultSymbol", "defaultLabel", "useDefaultSymbol", "isDefaultSymbolVisible"]);
    let info = v.get("valueExpressionInfo");
    let fields = v.list("fields");
    let (field, expression) = if info.present() {
        c.rest(info, &["expression"]);
        let Some(by) = expression(info.get("expression").text()) else {
            c.lost(EXPR, "valueExpressionInfo");
            c.lost(DROP, v.kind());
            return Ok(None);
        };
        by
    } else if let [one] = fields.as_slice()
        && !one.text().is_empty()
    {
        (one.text().to_string(), None)
    } else {
        c.lost(DROP, "fields");
        return Ok(None);
    };
    let mut classes = Vec::new();
    let mut class_labels = BTreeMap::new();
    let mut class_strokes = BTreeMap::new();
    let mut class_fills = BTreeMap::new();
    let mut off = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for group in v.list("groups") {
        check()?;
        c.rest(group, &["classes"]);
        for class in group.list("classes") {
            check()?;
            c.rest(class, &["symbol", "label", "values", "visible"]);
            let Some((s, stack)) = symbol(class.get("symbol"), c)? else { continue };
            let label = class.get("label").text();
            if label.len() > 512 {
                return Err(TOO_LARGE.into());
            }
            let visible = class.get("visible").enabled();
            let s = visible_symbol(s, visible, c);
            for value in class.list("values") {
                check()?;
                c.rest(value, &["fieldValues"]);
                let values = value.list("fieldValues");
                let [one] = values.as_slice() else {
                    c.lost(DROP, "fieldValues");
                    continue;
                };
                // XML class values are strings even when they look numeric.
                let key = match one {
                    Item::Json(serde_json::Value::Number(n)) => n.to_string(),
                    _ => one.text().to_owned(),
                };
                if classes.len() >= 1000 || !seen.insert(key.clone()) {
                    c.lost(DROP, "class");
                    continue;
                }
                if !label.is_empty() {
                    class_labels.insert(key.clone(), label.into());
                }
                if !visible {
                    off.insert(key.clone());
                }
                if visible && !stack.strokes.is_empty() {
                    class_strokes.insert(key.clone(), stack.strokes.clone());
                }
                if visible && !stack.fills.is_empty() {
                    class_fills.insert(key.clone(), stack.fills.clone());
                }
                classes.push((key, s));
            }
        }
    }
    let fallback = v.get("defaultSymbol");
    let show_other = fallback.present() && v.get("useDefaultSymbol").enabled() && v.get("isDefaultSymbolVisible").enabled();
    let (other, mut stack) =
        if fallback.present() { symbol(fallback, c)?.unwrap_or_else(|| (clear(), Stack::default())) } else { (clear(), Stack::default()) };
    if !show_other {
        stack = Stack::default();
    }
    let label = v.get("defaultLabel").text();
    if classes.is_empty() {
        c.lost(DROP, v.kind());
        return Ok(None);
    }
    Ok(Some(Renderer::Unique {
        field,
        expression,
        classes,
        other: visible_symbol(other, show_other, c),
        ramp: Ramp::default(),
        class_labels,
        other_label: (!label.is_empty()).then(|| label.into()),
        class_strokes,
        other_strokes: stack.strokes,
        class_fills,
        other_fills: stack.fills,
        keep_order: true,
        off,
        other_off: !show_other,
    }))
}

fn graduated(v: Item<'_>, c: &mut Coverage<'_>) -> Result<Option<Renderer>, String> {
    c.rest(v, &["field", "minimumBreak", "breaks", "valueExpressionInfo"]);
    let info = v.get("valueExpressionInfo");
    let field = if info.present() {
        c.rest(info, &["expression"]);
        let Some((field, None)) = expression(info.get("expression").text()) else {
            c.lost(EXPR, "valueExpressionInfo");
            c.lost(DROP, v.kind());
            return Ok(None);
        };
        field
    } else {
        v.get("field").text().into()
    };
    let lower = v.get("minimumBreak");
    let mut min = lower.num().unwrap_or(OPEN_BELOW);
    if !matches!(lower, Item::Missing) && lower.num().is_none() {
        c.lost(DROP, "minimumBreak");
    }
    let mut breaks = Vec::new();
    let mut symbols = Vec::new();
    let mut class_labels = BTreeMap::new();
    let mut class_strokes = BTreeMap::new();
    let mut class_fills = BTreeMap::new();
    let mut off = BTreeSet::new();
    for b in v.list("breaks") {
        check()?;
        c.rest(b, &["symbol", "label", "upperBound", "visible"]);
        // CIM may omit numeric zero. Null and malformed values are explicit,
        // and must never introduce a new class at zero.
        let bound = match b.get("upperBound") {
            Item::Missing => Some(0.),
            n => n.num(),
        };
        let Some(upper) = bound else {
            c.lost(DROP, "upperBound");
            continue;
        };
        if breaks.len() >= 1000 || upper < min || breaks.last().is_some_and(|x| *x >= upper) {
            c.lost(DROP, "class break");
            continue;
        }
        let Some((s, stack)) = symbol(b.get("symbol"), c)? else { continue };
        let label = b.get("label").text();
        if !label.is_empty() {
            class_labels.insert(breaks.len(), label.into());
        }
        let visible = b.get("visible").enabled();
        if !visible {
            off.insert(breaks.len());
        }
        if visible && !stack.strokes.is_empty() {
            class_strokes.insert(breaks.len(), stack.strokes);
        }
        if visible && !stack.fills.is_empty() {
            class_fills.insert(breaks.len(), stack.fills);
        }
        breaks.push(upper);
        symbols.push(visible_symbol(s, visible, c));
    }
    if field.is_empty() || breaks.is_empty() {
        c.lost(DROP, v.kind());
        return Ok(None);
    }
    // For a negative first break, zero would exclude the first class.
    if matches!(lower, Item::Missing) && breaks.first().is_some_and(|b| *b >= 0.) {
        min = 0.;
    }
    Ok(Some(Renderer::Graduated {
        field,
        classes: breaks.len(),
        breaks,
        symbols,
        min,
        class_labels,
        off,
        ramp: Ramp::default(),
        method: ClassMethod::Manual,
        class_strokes,
        class_fills,
    }))
}
