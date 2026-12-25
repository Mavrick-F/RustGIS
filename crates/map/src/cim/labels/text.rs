//! `CIMTextSymbol`: the font, colours, halo and callout of a label or of a layout's text.

use serde_json::Value;

use crate::Rgba;
use crate::cim::{Ctx, kind, symbol};
use crate::symbology::{BACKGROUND_PADDING, BACKGROUND_STROKE, CALLOUT_REACH, HALO_WIDTH, LabelBackground};
use rustgis_data::GeometryType;
use rustgis_data::loss::LossCode;

pub(in crate::cim) fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

pub(in crate::cim) fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or_default()
}

pub(in crate::cim) fn word<'v>(v: &'v Value, key: &str) -> &'v str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The entries of the list `key` (none for anything else).
pub(in crate::cim) fn list<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

/// The object `key`, when it is one.
pub(in crate::cim) fn object<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    v.get(key).filter(|o| o.is_object())
}

/// What a reader's notes call the text, and the codes its losses carry.
#[derive(Clone, Copy, Debug)]
pub(in crate::cim) struct Says {
    pub what: &'static str,
    pub approximated: LossCode,
    pub dropped: LossCode,
}

pub(in crate::cim) const LABELS: Says =
    Says { what: "labels", approximated: LossCode::ApproximatedArcgisLabel, dropped: LossCode::DroppedArcgisLabel };

pub(in crate::cim) const LAYOUT_TEXT: Says =
    Says { what: "layout texts", approximated: LossCode::ApproximatedArcgisElement, dropped: LossCode::DroppedArcgisElement };

/// A text symbol. Lengths are in points (1/72 inch).
#[derive(Clone, Debug, PartialEq)]
pub(in crate::cim) struct TextLook {
    pub font: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub size: f64,
    pub color: Rgba,
    /// The halo's colour and width.
    pub halo: Option<(Rgba, f32)>,
    /// The space added between letters.
    pub spacing: f64,
    pub capitals: bool,
    /// Turned this many degrees anticlockwise.
    pub angle: f64,
    /// Moved right and down.
    pub offset: [f64; 2],
    /// `Left`, `Center`, `Right` or `Justify`.
    pub across: String,
    /// `Top`, `Center`, `Baseline` or `Bottom`.
    pub down: String,
    /// Space added between lines.
    pub line_gap: f64,
    pub background: Option<LabelBackground>,
    /// A callout's line back to the feature reaches this far.
    pub leader: Option<f32>,
}

impl Default for TextLook {
    fn default() -> Self {
        TextLook {
            font: None,
            bold: false,
            italic: false,
            size: 10.0,
            color: Rgba::rgb(0, 0, 0),
            halo: None,
            spacing: 0.0,
            capitals: false,
            angle: 0.0,
            offset: [0.0; 2],
            across: String::new(),
            down: String::new(),
            line_gap: 0.0,
            background: None,
            leader: None,
        }
    }
}

/// The symbol inside a symbol reference, or `v` itself; both marked read.
pub(in crate::cim) fn referenced<'v>(v: &'v Value, ctx: &mut Ctx) -> &'v Value {
    ctx.seen(v);
    match object(v, "symbol") {
        Some(inner) if kind(v).ends_with("SymbolReference") => {
            ctx.seen(inner);
            inner
        }
        _ => v,
    }
}

/// A polygon or line symbol's plain colours: its fill, and its outline with the width in points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::cim) struct Plain {
    pub fill: Option<Rgba>,
    pub stroke: Option<(Rgba, f64)>,
}

impl Plain {
    /// Whether nothing shows.
    pub fn is_empty(&self) -> bool {
        self.fill.is_none_or(|c| c.a() == 0) && self.stroke.is_none_or(|(c, w)| c.a() == 0 || w <= 0.0)
    }
}

/// Reads the plain fill and outline of a polygon or line symbol (or a reference to one). A symbol
/// layer that is neither is noted as left out of `what`.
pub(in crate::cim) fn plain(v: &Value, says: Says, ctx: &mut Ctx) -> Plain {
    let symbol = referenced(v, ctx);
    let mut out = Plain::default();
    let mut left = 0usize;
    // The first symbol layer is drawn last, over the others.
    for l in list(symbol, "symbolLayers").iter().take(100) {
        ctx.seen(l);
        if !flag(l, "enable") {
            continue;
        }
        let color = l.get("color").and_then(|c| symbol::colour(c, ctx));
        let k = kind(l);
        if k.ends_with("SolidFill") && out.fill.is_none() {
            out.fill = color.filter(|c| c.a() > 0);
        } else if k.ends_with("SolidStroke") && out.stroke.is_none() {
            let width = num(l, "width").unwrap_or(1.0).max(0.0);
            out.stroke = color.filter(|c| c.a() > 0 && width > 0.0).map(|c| (c, width));
            left += list(l, "effects").len();
        } else if !(k.ends_with("SolidFill") || k.ends_with("SolidStroke")) || color.is_some_and(|c| c.a() > 0) {
            left += 1;
        }
    }
    if left > 0 {
        ctx.approximated(
            says.approximated,
            format!("{} with several symbol layers or patterns, drawn as a plain fill and outline", says.what),
        );
    }
    out
}

/// A font's family, and whether its style is bold and slanted. The rest of a style that is neither
/// (`Light`, `Narrow`) comes last.
fn face(family: &str, style: &str) -> (Option<String>, bool, bool, String) {
    let (mut bold, mut italic, mut other) = (false, false, Vec::new());
    for w in style.split_whitespace() {
        match w.to_ascii_lowercase().as_str() {
            "regular" | "normal" | "roman" | "book" | "standard" => {}
            "bold" | "semibold" | "demibold" | "demi" | "extrabold" | "heavy" | "black" => bold = true,
            "italic" | "oblique" => italic = true,
            _ => other.push(w),
        }
    }
    (crate::symbology::font_name(family), bold, italic, other.join(" "))
}

/// Reads a text symbol, or a reference to one.
pub(in crate::cim) fn read(v: &Value, says: Says, ctx: &mut Ctx) -> TextLook {
    let t = referenced(v, ctx);
    let mut look = TextLook::default();
    if kind(t) != "CIMTextSymbol" {
        return look;
    }
    let (font, bold, italic, other) = face(word(t, "fontFamilyName"), word(t, "fontStyleName"));
    if !other.is_empty() {
        ctx.approximated(says.approximated, format!("{} in the font style \"{other}\", drawn in the regular weight and width", says.what));
    }
    let size = num(t, "height").filter(|h| *h > 0.0).unwrap_or(10.0);
    look = TextLook { font, bold, italic, size, ..look };
    if let Some(s) = object(t, "symbol") {
        let p = plain(s, says, ctx);
        // A transparent or missing fill still leaves a place for the text, unseen.
        look.color = p.fill.unwrap_or(if symbol_shows(s) { look.color } else { Rgba::new(0, 0, 0, 0) });
        if p.stroke.is_some() {
            ctx.dropped(says.dropped, format!("the outline of the letters of {}", says.what));
        }
    }
    if let Some(h) = object(t, "haloSymbol") {
        let p = plain(h, says, ctx);
        let width = num(t, "haloSize").unwrap_or(0.0).min(*HALO_WIDTH.end());
        look.halo = p.fill.filter(|_| width > 0.0).map(|c| (c, width as f32));
    }
    look.spacing = num(t, "letterSpacing").unwrap_or(0.0) / 100.0 * size;
    look.capitals = word(t, "textCase").eq_ignore_ascii_case("Allcaps");
    look.angle = num(t, "angle").unwrap_or(0.0) % 360.0;
    look.offset = [num(t, "offsetX").unwrap_or(0.0), -num(t, "offsetY").unwrap_or(0.0)];
    look.across = word(t, "horizontalAlignment").to_string();
    look.down = word(t, "verticalAlignment").to_string();
    look.line_gap = num(t, "lineGap").unwrap_or(0.0);
    let mut left: Vec<&str> = Vec::new();
    for (key, name) in [("underline", "underlined"), ("strikethrough", "struck through"), ("smallCaps", "in small capitals")] {
        if flag(t, key) {
            left.push(name);
        }
    }
    if num(t, "shadowOffsetX").unwrap_or(0.0) != 0.0 || num(t, "shadowOffsetY").unwrap_or(0.0) != 0.0 {
        left.push("with a shadow");
    }
    if !matches!(word(t, "fontEffects"), "" | "Normal") {
        left.push("raised or lowered");
    }
    if num(t, "letterWidth").is_some_and(|w| w != 100.0 && w != 0.0) {
        left.push("stretched");
    }
    if !left.is_empty() {
        ctx.dropped(says.dropped, format!("{} {}", says.what, left.join(", ")));
    }
    if let Some(c) = object(t, "shadowColor") {
        ctx.seen(c);
    }
    if let Some(p) = object(t, "symbol3DProperties") {
        ctx.seen(p);
    }
    if let Some(c) = object(t, "callout") {
        callout(c, &mut look, says, ctx);
    }
    look
}

/// Whether any symbol layer of `v` is switched on.
fn symbol_shows(v: &Value) -> bool {
    let layers = list(object(v, "symbol").unwrap_or(v), "symbolLayers");
    layers.iter().any(|l| flag(l, "enable"))
}

/// The room a callout keeps round its text: across, and up and down.
fn margin(v: &Value, ctx: &mut Ctx) -> [f32; 2] {
    let Some(m) = object(v, "margin") else { return [0.0; 2] };
    if kind(m) != "CIMTextMargin" {
        return [0.0; 2];
    }
    ctx.seen(m);
    let side = |a: &str, b: &str| {
        let mean = (num(m, a).unwrap_or(0.0) + num(m, b).unwrap_or(0.0)) / 2.0;
        mean.clamp(*BACKGROUND_PADDING.start(), *BACKGROUND_PADDING.end()) as f32
    };
    [side("left", "right"), side("top", "bottom")]
}

fn background(p: Plain, padding: [f32; 2], radius: f64) -> Option<LabelBackground> {
    (!p.is_empty()).then(|| LabelBackground {
        fill: p.fill,
        stroke: p.stroke.map(|(c, _)| c),
        stroke_width: p.stroke.map_or(0.0, |(_, w)| w.min(*BACKGROUND_STROKE.end())) as f32,
        padding,
        radius: radius.clamp(*BACKGROUND_PADDING.start(), *BACKGROUND_PADDING.end()) as f32,
    })
}

/// How far a callout's line may reach, in points.
const REACH: f32 = 60.0;

fn callout(c: &Value, look: &mut TextLook, says: Says, ctx: &mut Ctx) {
    let leader = |key: &str, look: &mut TextLook, ctx: &mut Ctx| {
        if let Some(l) = object(c, key)
            && !plain(l, says, ctx).is_empty()
        {
            look.leader = Some(REACH.clamp(*CALLOUT_REACH.start() as f32, *CALLOUT_REACH.end() as f32));
            ctx.approximated(says.approximated, format!("the leader lines of {}, drawn as RustGIS's callouts", says.what));
        }
    };
    let back = |ctx: &mut Ctx| object(c, "backgroundSymbol").map(|b| plain(b, says, ctx)).unwrap_or_default();
    match kind(c) {
        k @ ("CIMBalloonCallout" | "CIMCompositeCallout" | "CIMBackgroundCallout") => {
            ctx.seen(c);
            let radius = match word(c, "balloonStyle") {
                "RoundedRectangle" => look.size * 0.3,
                "Oval" => {
                    ctx.approximated(says.approximated, format!("oval balloons behind {}, drawn as rounded rectangles", says.what));
                    look.size
                }
                _ => num(c, "cornerRadius").unwrap_or(0.0),
            };
            look.background = background(back(ctx), margin(c, ctx), radius);
            leader("leaderLineSymbol", look, ctx);
            if k == "CIMBackgroundCallout" && object(c, "accentBarSymbol").is_some_and(|a| !plain(a, says, ctx).is_empty()) {
                ctx.dropped(says.dropped, format!("the accent bar beside {}", says.what));
            }
            if num(c, "shadowXOffset").unwrap_or(0.0) != 0.0 || num(c, "shadowYOffset").unwrap_or(0.0) != 0.0 {
                ctx.dropped(says.dropped, format!("the shadow of the callouts of {}", says.what));
            }
        }
        "CIMPointSymbolCallout" => {
            ctx.seen(c);
            if let Some(s) = object(c, "pointSymbol")
                && let Some(d) = symbol::read(s, GeometryType::Point, ctx)
            {
                let shown =
                    Plain { fill: Some(d.symbol.fill), stroke: Some((d.symbol.stroke, f64::from(d.symbol.stroke_width) / crate::cim::PT)) };
                look.background = background(shown, margin(c, ctx), look.size * 0.2);
            }
            ctx.approximated(says.approximated, format!("the marker behind {} (a road shield), drawn as a rounded box", says.what));
            leader("leaderLineSymbol", look, ctx);
        }
        "CIMSimpleLineCallout" => {
            ctx.seen(c);
            leader("lineSymbol", look, ctx);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::with_ctx;
    use super::*;
    use serde_json::json;

    fn read_one(v: &Value) -> (TextLook, usize) {
        with_ctx(|ctx| read(v, LABELS, ctx))
    }

    #[test]
    fn a_text_symbol_keeps_its_font_and_size() {
        let v = json!({"type": "CIMSymbolReference", "symbol": {
            "type": "CIMTextSymbol", "fontFamilyName": "Tahoma", "fontStyleName": "Bold Italic", "height": 8.5,
            "letterSpacing": 10, "letterWidth": 100, "textCase": "Allcaps", "offsetX": 2, "offsetY": 3, "haloSize": 1,
            "horizontalAlignment": "Center", "verticalAlignment": "Bottom", "fontEffects": "Normal"
        }});
        let (look, notes) = read_one(&v);
        assert_eq!((look.font.as_deref(), look.bold, look.italic, look.size), (Some("Tahoma"), true, true, 8.5));
        assert!((look.spacing - 0.85).abs() < 1e-9 && look.capitals && look.halo.is_none());
        assert_eq!((look.offset, look.across.as_str(), look.down.as_str()), ([2.0, -3.0], "Center", "Bottom"));
        assert_eq!(notes, 0);
    }

    #[test]
    fn what_a_text_symbol_loses_is_said() {
        let symbol = |more: Value| {
            let mut v = json!({"type": "CIMTextSymbol", "fontFamilyName": "Arial", "fontStyleName": "Regular", "height": 10});
            if let (Some(a), Some(b)) = (v.as_object_mut(), more.as_object()) {
                a.extend(b.clone());
            }
            v
        };
        assert_eq!(read_one(&symbol(json!({}))).1, 0);
        for lossy in [
            json!({"underline": true}),
            json!({"shadowOffsetX": 1}),
            json!({"fontStyleName": "Light"}),
            json!({"fontEffects": "Superscript"}),
            json!({"callout": {"type": "CIMPointSymbolCallout"}}),
            json!({"callout": {"type": "CIMBalloonCallout", "balloonStyle": "Oval"}}),
        ] {
            assert_eq!(read_one(&symbol(lossy.clone())).1, 1, "{lossy}");
        }
    }

    #[test]
    fn a_balloon_is_a_background() {
        let plain = Plain { fill: Some(Rgba::rgb(255, 255, 255)), stroke: Some((Rgba::rgb(0, 0, 0), 0.5)) };
        let b = background(plain, [5.0, 1.0], 0.0).unwrap();
        assert_eq!((b.fill, b.stroke_width, b.padding, b.radius), (Some(Rgba::rgb(255, 255, 255)), 0.5, [5.0, 1.0], 0.0));
        assert_eq!(background(Plain::default(), [5.0, 1.0], 0.0), None);
    }
}
