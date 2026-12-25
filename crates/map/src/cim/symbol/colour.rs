//! Colours of every CIM colour model, and colour ramps.
//!
//! The conversions are the published ones: HSV, HSL and grey by their definitions, XYZ to sRGB by
//! IEC 61966-2-1. CMYK is converted without a printer's profile, `255 × (1 − C)(1 − K)`, as Pro
//! shows it while a map's colour management is off (its default). A CIELAB colour is taken through
//! an RGB of gamma 1.8 with Apple's primaries and a D65 white: not sRGB, but what gives, to the
//! last digit, the class colours Pro worked out from ramps of CIELAB colours and wrote beside them.

use serde_json::Value;

use super::value::{get, list, num, num_or, numbers, word};
use crate::cim::{Ctx, kind};
use crate::color::{CustomRamp, MAX_RAMP_STOPS, RampKind};
use crate::{Ramp, Rgba};
use rustgis_data::loss::LossCode;

/// A colour before it is rounded: red, green and blue 0 to 255, opacity 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Tone {
    rgb: [f64; 3],
    alpha: f64,
    /// Its hue, saturation and value as given, for a ramp round the colour wheel.
    hsv: Option<[f64; 3]>,
}

impl Tone {
    fn rgba(self) -> Rgba {
        let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
        let [r, g, b] = self.rgb;
        Rgba::new(byte(r), byte(g), byte(b), byte(self.alpha * 255.0))
    }
}

/// Reads a colour of any colour model (`CIMRGBColor`, `CIMCMYKColor`, …), or the `[r, g, b, a]`
/// of a mobile symbol. `None` for no colour, which draws nothing.
pub(in crate::cim) fn colour(v: &Value, ctx: &mut Ctx) -> Option<Rgba> {
    tone(v, ctx, 0).map(Tone::rgba)
}

fn tone(v: &Value, ctx: &mut Ctx, depth: usize) -> Option<Tone> {
    if let Some(a) = v.as_array() {
        let n: Vec<f64> = a.iter().filter_map(super::value::number).collect();
        let [r, g, b, rest @ ..] = n.as_slice() else { return None };
        return Some(Tone { rgb: [*r, *g, *b], alpha: rest.first().map_or(1.0, |a| a / 255.0), hsv: None });
    }
    if !v.is_object() || depth > 4 {
        return None;
    }
    let n = numbers(v, "values");
    let at = |i: usize| n.get(i).copied().unwrap_or(0.0);
    let alpha = |i: usize| (n.get(i).copied().unwrap_or(100.0) / 100.0).clamp(0.0, 1.0);
    let of = |rgb: [f64; 3], a: f64| Some(Tone { rgb, alpha: a, hsv: None });
    let read = match kind(v) {
        "CIMRGBColor" => of([at(0), at(1), at(2)], alpha(3)),
        "CIMHSVColor" => Some(Tone { rgb: from_hsv([at(0), at(1), at(2)]), alpha: alpha(3), hsv: Some([at(0), at(1), at(2)]) }),
        "CIMHSLColor" => of(from_hsl([at(0), at(1), at(2)]), alpha(3)),
        "CIMGrayColor" => of([at(0); 3], alpha(1)),
        "CIMCMYKColor" => {
            let k = 1.0 - (at(3) / 100.0).clamp(0.0, 1.0);
            of([at(0), at(1), at(2)].map(|c| 255.0 * (1.0 - (c / 100.0).clamp(0.0, 1.0)) * k), alpha(4))
        }
        "CIMLABColor" => of(from_lab([at(0), at(1), at(2)]), alpha(3)),
        "CIMXYZColor" => of(from_xyz([at(0), at(1), at(2)]), alpha(3)),
        "CIMSpotColor" => {
            // An ink: shown in the colour its definition gives for a screen, as strong as its tint.
            let space = get(v, "colorSpace").filter(|s| kind(s) == "CIMSpotColorSpace");
            let shown = space.and_then(|s| get(s, "alternativeColor").or_else(|| get(s, "bookColor")));
            if let Some(s) = space {
                ctx.seen(s);
            }
            match shown.and_then(|c| tone(c, ctx, depth + 1)) {
                Some(t) => {
                    let tint = (n.first().copied().unwrap_or(100.0) / 100.0).clamp(0.0, 1.0);
                    of(t.rgb.map(|c| 255.0 + (c - 255.0) * tint), alpha(1) * t.alpha)
                }
                None => {
                    ctx.approximated(LossCode::ApproximatedArcgisSymbol, "spot colors with no color for the screen, drawn gray");
                    of([128.0; 3], alpha(1))
                }
            }
        }
        _ => return None,
    };
    if let Some(space) = get(v, "colorSpace").filter(|s| kind(s) == "CIMICCColorSpace") {
        ctx.seen(space);
    }
    ctx.seen(v);
    read
}

fn from_hsv([h, s, v]: [f64; 3]) -> [f64; 3] {
    let (s, v) = ((s / 100.0).clamp(0.0, 1.0), (v / 100.0).clamp(0.0, 1.0));
    // A hue of none (-1) is a gray's.
    let c = v * s;
    hue(h, c).map(|x| 255.0 * (x + v - c))
}

fn from_hsl([h, s, l]: [f64; 3]) -> [f64; 3] {
    let (s, l) = ((s / 100.0).clamp(0.0, 1.0), (l / 100.0).clamp(0.0, 1.0));
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    hue(h, c).map(|x| 255.0 * (x + l - c / 2.0))
}

/// The pure hue `h` (degrees) of chroma `c`.
fn hue(h: f64, c: f64) -> [f64; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    match h as u8 {
        0 => [c, x, 0.0],
        1 => [x, c, 0.0],
        2 => [0.0, c, x],
        3 => [0.0, x, c],
        4 => [x, 0.0, c],
        _ => [c, 0.0, x],
    }
}

fn to_hsv([r, g, b]: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = [r, g, b].map(|c| (c / 255.0).clamp(0.0, 1.0));
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d <= 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    [h, if max > 0.0 { 100.0 * d / max } else { 0.0 }, 100.0 * max]
}

/// CIE XYZ (Y 0 to 100, D65) to sRGB, IEC 61966-2-1.
fn from_xyz(xyz: [f64; 3]) -> [f64; 3] {
    let [x, y, z] = xyz.map(|v| v / 100.0);
    [
        3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z,
        -0.969_266 * x + 1.876_010_8 * y + 0.041_556 * z,
        0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z,
    ]
    .map(|c| 255.0 * if c <= 0.003_130_8 { 12.92 * c.max(0.0) } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 })
}

/// The D65 white, and Apple's RGB primaries with it: to XYZ and back.
const WHITE: [f64; 3] = [0.950_47, 1.0, 1.088_83];
const TO_XYZ: [[f64; 3]; 3] =
    [[0.449_728_8, 0.316_248_6, 0.184_492_6], [0.244_652_5, 0.672_028_3, 0.083_319_2], [0.025_184_8, 0.141_182_4, 0.922_462_8]];
const FROM_XYZ: [[f64; 3]; 3] =
    [[2.951_537_3, -1.289_411_6, -0.473_844_5], [-1.085_109_3, 1.990_856_6, 0.037_202_6], [0.085_493_4, -0.269_496_4, 1.091_297_5]];
const GAMMA: f64 = 1.8;

fn times(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|r| r.iter().zip(v).map(|(a, b)| a * b).sum())
}

/// CIE 1976 L*a*b* to red, green and blue.
fn from_lab([l, a, b]: [f64; 3]) -> [f64; 3] {
    let fy = (l + 16.0) / 116.0;
    let f = |t: f64| if t > 6.0 / 29.0 { t.powi(3) } else { 3.0 * (6.0f64 / 29.0).powi(2) * (t - 4.0 / 29.0) };
    let [x, y, z] = [fy + a / 500.0, fy, fy - b / 200.0].map(f);
    times(&FROM_XYZ, [x * WHITE[0], y * WHITE[1], z * WHITE[2]]).map(|c| 255.0 * c.clamp(0.0, 1.0).powf(1.0 / GAMMA))
}

fn to_lab(rgb: [f64; 3]) -> [f64; 3] {
    let [x, y, z] = times(&TO_XYZ, rgb.map(|c| (c / 255.0).clamp(0.0, 1.0).powf(GAMMA)));
    let f = |t: f64| if t > 216.0 / 24389.0 { t.cbrt() } else { (24389.0 / 27.0 * t + 16.0) / 116.0 };
    let [x, y, z] = [f(x / WHITE[0]), f(y / WHITE[1]), f(z / WHITE[2])];
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

/// What a blended part of a ramp goes through between its two colours.
#[derive(Clone, Copy, PartialEq)]
enum Path {
    /// Straight through CIELAB.
    Lab,
    /// Round a colour wheel (hue, then two channels blended straight): HSV, HSL or CIELAB's hue.
    Hsv,
    Hsl,
    Lch,
}

/// A colour `t` (0 to 1) of the way from `a` to `b` by `path`; `turn` is how the hue goes.
fn between(a: Tone, b: Tone, t: f64, path: Path, turn: &str) -> Tone {
    let mix = |p: f64, q: f64| p + (q - p) * t;
    let alpha = mix(a.alpha, b.alpha);
    let lch = |c: Tone| {
        let [l, a, b] = to_lab(c.rgb);
        [b.atan2(a).to_degrees(), a.hypot(b), l]
    };
    let hsl = |c: Tone| {
        let [h, s, v] = to_hsv(c.rgb).map(|x| x / 100.0);
        let l = v * (1.0 - s / 2.0);
        let m = l.min(1.0 - l);
        [100.0 * h, if m > 0.0 { 100.0 * (v - l) / m } else { 0.0 }, 100.0 * l]
    };
    let hsv = |c: Tone| c.hsv.unwrap_or_else(|| to_hsv(c.rgb));
    let (p, q) = match path {
        Path::Lab => {
            let (p, q) = (to_lab(a.rgb), to_lab(b.rgb));
            let lab = [mix(p[0], q[0]), mix(p[1], q[1]), mix(p[2], q[2])];
            // Its ends as they are: a colour out of the RGB's range isn't taken round.
            let rgb = if t <= 0.0 {
                a.rgb
            } else if t >= 1.0 {
                b.rgb
            } else {
                from_lab(lab)
            };
            return Tone { rgb, alpha, hsv: None };
        }
        Path::Hsv => (hsv(a), hsv(b)),
        Path::Hsl => (hsl(a), hsl(b)),
        Path::Lch => (lch(a), lch(b)),
    };
    // A gray has no hue of its own: it takes the other end's.
    let (h0, h1) = match (p[1] <= 1e-6, q[1] <= 1e-6) {
        (true, false) => (q[0], q[0]),
        (false, true) => (p[0], p[0]),
        _ => (p[0], q[0]),
    };
    let by = match turn {
        "Clockwise" => (h1 - h0).rem_euclid(360.0),
        "CounterClockwise" | "Counterclockwise" => -(h0 - h1).rem_euclid(360.0),
        // The shorter way round.
        _ => (h1 - h0 + 180.0).rem_euclid(360.0) - 180.0,
    };
    let (h, s, v) = (h0 + by * t, mix(p[1], q[1]), mix(p[2], q[2]));
    let rgb = match path {
        Path::Hsl => from_hsl([h, s, v]),
        Path::Lch => {
            let (sin, cos) = h.to_radians().sin_cos();
            from_lab([v, s * cos, s * sin])
        }
        _ => from_hsv([h, s, v]),
    };
    Tone { rgb, alpha, hsv: None }
}

/// A part of a ramp, from its start (0) to its end (1) of the whole.
struct Part {
    from: f64,
    to: f64,
    how: How,
}

enum How {
    Blend(Tone, Tone, Path, String),
    /// Colours side by side, each as wide.
    Steps(Vec<Tone>),
}

/// The most parts a ramp is read from: a multipart ramp of matplotlib's colours has 255.
const MAX_PARTS: usize = 1024;

/// Reads a colour ramp as one of RustGIS's own kind: blended parts sampled finely enough that a
/// straight blend between two stops draws them (each part's ends always among them), lists of
/// colours as they are. `None` for one that can't be read.
pub(in crate::cim) fn ramp(v: &Value, name: &str, ctx: &mut Ctx) -> Option<Ramp> {
    let mut parts = Vec::new();
    collect(v, 0.0, 1.0, &mut parts, ctx, 0);
    let name = if name.trim().is_empty() { "ArcGIS" } else { name };
    if let [Part { how: How::Steps(colours), .. }] = parts.as_slice() {
        let stops: Vec<(Option<f64>, Rgba)> = colours.iter().take(MAX_RAMP_STOPS).map(|c| (None, c.rgba())).collect();
        return CustomRamp::new(name, RampKind::Qualitative, stops).ok().map(|r| Ramp::Custom(Box::new(r)));
    }
    if parts.is_empty() {
        return None;
    }
    // As many samples of each blended part as there is room for: a hue's way round bends most.
    let room = (MAX_RAMP_STOPS / parts.len()).saturating_sub(1).clamp(1, 16);
    let mut stops: Vec<(Option<f64>, Rgba)> = Vec::new();
    let mut push = |at: f64, c: Rgba| {
        let at = at.clamp(0.0, 1.0);
        if stops.last() != Some(&(Some(at), c)) {
            stops.push((Some(at), c));
        }
    };
    for p in &parts {
        let on = |t: f64| p.from + (p.to - p.from) * t;
        match &p.how {
            How::Blend(a, b, path, turn) => {
                let n = if a.rgba() == b.rgba() { 1 } else { room };
                for i in 0..=n {
                    let t = i as f64 / n as f64;
                    push(on(t), between(*a, *b, t, *path, turn).rgba());
                }
            }
            How::Steps(colours) => {
                let n = colours.len() as f64;
                for (i, c) in colours.iter().enumerate() {
                    push(on(i as f64 / n), c.rgba());
                    push(on((i + 1) as f64 / n), c.rgba());
                }
            }
        }
    }
    if stops.len() > MAX_RAMP_STOPS {
        // Every so many, the last among them.
        let (n, step) = (stops.len(), stops.len().div_ceil(MAX_RAMP_STOPS - 1).max(1));
        stops = stops.into_iter().enumerate().filter(|(i, _)| i % step == 0 || i + 1 == n).map(|(_, s)| s).collect();
        ctx.approximated(LossCode::ApproximatedArcgisRenderer, "color ramps of more parts than RustGIS keeps, thinned");
    }
    CustomRamp::new(name, RampKind::Sequential, stops).ok().map(|r| Ramp::Custom(Box::new(r)))
}

fn collect(v: &Value, from: f64, to: f64, out: &mut Vec<Part>, ctx: &mut Ctx, depth: usize) {
    if depth > 4 || out.len() >= MAX_PARTS {
        return;
    }
    if let Some(space) = get(v, "colorSpace").filter(|s| kind(s) == "CIMICCColorSpace") {
        ctx.seen(space);
    }
    match kind(v) {
        "CIMMultipartColorRamp" => {
            let parts = list(v, "colorRamps");
            let given = numbers(v, "weights");
            let weight = |i: usize| given.get(i).copied().filter(|w| *w > 0.0).unwrap_or(1.0);
            let total: f64 = (0..parts.len()).map(weight).sum();
            let mut at = 0.0;
            for (i, p) in parts.iter().enumerate().take(MAX_PARTS) {
                let next = at + weight(i) / total;
                collect(p, from + (to - from) * at, from + (to - from) * next, out, ctx, depth + 1);
                at = next;
            }
            ctx.seen(v);
        }
        "CIMLinearContinuousColorRamp" | "CIMPolarContinuousColorRamp" => {
            let end = |k: &str, ctx: &mut Ctx| get(v, k).and_then(|c| tone(c, ctx, 0));
            let (Some(a), Some(b)) = (end("fromColor", ctx), end("toColor", ctx)) else { return };
            let path = if kind(v) == "CIMLinearContinuousColorRamp" {
                Path::Lab
            } else {
                match word(
                    v,
                    "interpolationSpace",
                    &["RGB", "CMYK", "Gray", "HSV", "HLS", "XYZ", "LAB", "Spot"],
                    LossCode::ApproximatedArcgisRenderer,
                    ctx,
                ) {
                    "HLS" => Path::Hsl,
                    "LAB" => Path::Lch,
                    "" | "HSV" => Path::Hsv,
                    _ => {
                        ctx.approximated(LossCode::ApproximatedArcgisRenderer, "color ramps blended round a space without hues, by HSV");
                        Path::Hsv
                    }
                }
            };
            let turn = word(v, "polarDirection", &["Auto", "Clockwise", "Counterclockwise"], LossCode::ApproximatedArcgisRenderer, ctx);
            out.push(Part { from, to, how: How::Blend(a, b, path, turn.to_string()) });
            ctx.seen(v);
        }
        "CIMFixedColorRamp" => {
            let colours: Vec<Tone> = list(v, "colors").iter().take(MAX_RAMP_STOPS).filter_map(|c| tone(c, ctx, 0)).collect();
            if !colours.is_empty() {
                out.push(Part { from, to, how: How::Steps(colours) });
            }
            ctx.seen(v);
        }
        "CIMRandomHSVColorRamp" => {
            // Colours of its own choosing within the same ranges: every class keeps the colour the
            // file gives it, so these only stand for new classes.
            let range = |lo: &str, hi: &str, most: f64| (num_or(v, lo, 0.0), num_or(v, hi, most));
            let (h, s, l) = (range("minH", "maxH", 360.0), range("minS", "maxS", 100.0), range("minV", "maxV", 100.0));
            let a = range("minAlpha", "maxAlpha", 100.0);
            let mut state = num(v, "seed").unwrap_or(1.0) as i64 as u64;
            let mut pick = |(lo, hi): (f64, f64)| {
                // splitmix64 (Steele, Lea & Flood, 2014).
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                lo + (hi - lo) * ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
            };
            let colours = (0..32)
                .map(|_| Tone { rgb: from_hsv([pick(h), pick(s), pick(l)]), alpha: (pick(a) / 100.0).clamp(0.0, 1.0), hsv: None })
                .collect();
            out.push(Part { from, to, how: How::Steps(colours) });
            ctx.seen(v);
        }
        _ => {}
    }
}

/// The colour a ramp shows as overall, for what RustGIS draws in one colour.
pub(super) fn average(r: &Ramp) -> Rgba {
    let mut sum = [0.0f64; 4];
    for i in 0..=16 {
        for (s, c) in sum.iter_mut().zip(r.at(f64::from(i) / 16.0).0) {
            *s += f64::from(c) / 17.0;
        }
    }
    Rgba(sum.map(|c| c.round().clamp(0.0, 255.0) as u8))
}
