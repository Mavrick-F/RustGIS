//! Raster colorizers (`CIMRasterStretchColorizer`, `…ClassifyColorizer`, `…UniqueValueColorizer`,
//! `…RGBColorizer`, …) onto a [`Style`]'s raster settings.
//!
//! A stretch by the whole dataset's statistics is worked out from those the file holds (its
//! minimum, maximum, mean, deviation and histogram), as fixed bounds: the same as ArcGIS's
//! whatever sample of the raster is read.

use std::collections::BTreeMap;

use serde_json::Value;

use super::symbol::{self, colour, flag, get, list, num, num_or, numbers, ramp, text, word};
use super::{Ctx, Style, kind};
use crate::color::{CustomRamp, MAX_RAMP_STOPS, RampKind};
use crate::raster::{MAX_UNIQUE_VALUES, RasterMask, RasterRenderer, RasterStyle, Resampling, Stretch};
use crate::symbology::ClassMethod;
use crate::{Ramp, Rgba};
use rustgis_data::loss::LossCode;

const APPROXIMATED: LossCode = LossCode::ApproximatedArcgisRenderer;
const DROPPED: LossCode = LossCode::DroppedArcgisRenderer;
const RESAMPLING: &[&str] = &[
    "NearestNeighbor",
    "BilinearInterpolation",
    "CubicConvolution",
    "Majority",
    "BilinearInterpolationPlus",
    "BilinearGaussianBlur",
    "BilinearGaussianBlurPlus",
    "Average",
    "Minimum",
    "Maximum",
    "VectorAverage",
];
const STRETCHES: &[&str] = &[
    "None",
    "DefaultFromSource",
    "Custom",
    "StandardDeviations",
    "HistogramEqualize",
    "MinimumMaximum",
    "HistogramSpecification",
    "PercentMinimumMaximum",
    "Count",
    "ESRI",
    "SquareRoot",
    "Logarithm",
];
const STATISTICS: &[&str] = &["AreaOfView", "Dataset", "GlobalStats"];
/// The most classes read, and the highest band.
const MAX_CLASSES: usize = 65_536;
const MAX_BAND: f64 = 4096.0;

pub(super) fn read(colorizer: &Value, style: &mut Style, ctx: &mut Ctx) {
    let v = colorizer;
    let mut mask = RasterMask::default();
    let mut gamma = 1.0;
    let found = match kind(v) {
        "CIMRasterStretchColorizer" => {
            for c in list(v, "stretchClasses") {
                symbol::off(c, ctx, 0);
            }
            let shades = get(v, "colorRamp").and_then(|r| ramp(r, text(v, "colorScheme"), ctx)).unwrap_or_else(|| gray(ctx));
            // (Applied to the stretched value, before the ramp colors it: the ramp bends with it.)
            let shades = if flag(v, "useGammaStretch") { bent(shades, num_or(v, "gammaValue", 1.0), flag(v, "invert")) } else { shades };
            let by = word(v, "stretchType", STRETCHES, APPROXIMATED, ctx);
            let bounds = bounds(v, by, "stretchStats", ["customStretchMin", "customStretchMax"], num_or(v, "standardDeviationParam", 2.0));
            if flag(v, "displayBackgroundValue") && get(v, "backgroundColor").and_then(|c| colour(c, ctx)).is_none_or(|c| c.a() == 0) {
                mask.values = vec![num_or(v, "backgroundValue", 0.0)];
            }
            let stretch = stretch(v, by, bounds.map(|b| Stretch::custom(b[0], b[1])), num_or(v, "standardDeviationParam", 2.0), ctx);
            Some((RasterRenderer::Stretch { band: band(v, "bandIndex"), ramp: shades, invert: flag(v, "invert") }, stretch))
        }
        "CIMRasterRGBColorizer" => Some(rgb(v, &mut gamma, ctx)),
        "CIMRasterClassifyColorizer" => classify(v, &mut mask, ctx),
        "CIMRasterUniqueValueColorizer" => unique(v, ctx),
        "CIMRasterColorMapColorizer" => Some((table(v, ctx), Stretch::None)),
        "CIMRasterShadedReliefColorizer" => Some((relief(v, ctx), Stretch::None)),
        // The rest are reported as they are found unread, the raster drawn as RustGIS would.
        _ => None,
    };
    // (Unique values of a table's field are noted.)
    if found.is_some() || kind(v) == "CIMRasterUniqueValueColorizer" {
        ctx.seen(v);
    }
    for k in ["stretchStats", "stretchStatsRed", "stretchStatsGreen", "stretchStatsBlue"] {
        if let Some(s) = get(v, k).filter(|s| kind(s) == "StatsHistogram") {
            ctx.seen(s);
        }
    }
    let Some((renderer, stretch)) = found else { return };
    for k in ["noDataColor", "backgroundColor", "exclusionColor"] {
        if let Some(c) = get(v, k) {
            let shown = colour(c, ctx).is_some_and(|c| c.a() > 0);
            if shown && k == "noDataColor" {
                ctx.approximated(APPROXIMATED, "a color for a raster's cells without data, left clear");
            } else if shown && k == "backgroundColor" && flag(v, "displayBackgroundValue") {
                ctx.approximated(APPROXIMATED, "a color for a raster's background value, drawn as its other values");
            }
        }
    }
    if let Some(f) = get(v, "numberFormat") {
        symbol::off(f, ctx, 0);
    }
    if num_or(v, "sharpening", 0.0) != 0.0 {
        ctx.approximated(APPROXIMATED, "a raster's sharpening, not applied");
    }
    let resampling = match word(v, "resamplingType", RESAMPLING, APPROXIMATED, ctx) {
        "BilinearInterpolation" | "BilinearInterpolationPlus" => Resampling::Bilinear,
        "CubicConvolution" => {
            ctx.approximated(APPROXIMATED, "cubic resampling, drawn bilinear");
            Resampling::Bilinear
        }
        "" | "NearestNeighbor" => Resampling::Nearest,
        "Majority" => {
            ctx.approximated(APPROXIMATED, "resampling by majority, drawn by the nearest cell");
            Resampling::Nearest
        }
        _ => {
            ctx.approximated(APPROXIMATED, "resampling that averages or blurs cells, drawn bilinear");
            Resampling::Bilinear
        }
    };
    style.raster = Some(RasterStyle {
        renderer,
        stretch,
        dra: in_view(v, ctx),
        resampling,
        brightness: num_or(v, "brightness", 0.0).clamp(-100.0, 100.0),
        contrast: num_or(v, "contrast", 0.0).clamp(-100.0, 100.0),
        gamma: if gamma > 0.0 { gamma.clamp(0.1, 10.0) } else { 1.0 },
        rotation: 0.0,
        mask,
        curve: crate::curve::ToneCurve::default(),
    });
}

/// A band by its number from 0.
fn band(v: &Value, k: &str) -> usize {
    num_or(v, k, 0.0).clamp(0.0, MAX_BAND) as usize
}

fn gray(ctx: &mut Ctx) -> Ramp {
    ctx.approximated(APPROXIMATED, "a stretch without a color ramp RustGIS reads, drawn black to white");
    let stops = vec![(None, Rgba::rgb(0, 0, 0)), (None, Rgba::rgb(255, 255, 255))];
    CustomRamp::new("Black to White", RampKind::Sequential, stops).map_or_else(|_| Ramp::default(), |r| Ramp::Custom(Box::new(r)))
}

/// `ramp` as a stretch of this `gamma` runs through it: what a value `t` of the way along the
/// stretch takes from it is `ramp` at t^(1/gamma), counted from its other end when `inverted`.
fn bent(ramp: Ramp, gamma: f64, inverted: bool) -> Ramp {
    let steps = matches!(&ramp, Ramp::Custom(r) if r.kind() == RampKind::Qualitative);
    if steps || !(0.01..=100.0).contains(&gamma) || (gamma - 1.0).abs() < 1e-6 {
        return ramp;
    }
    const PARTS: u32 = 64;
    let mut stops: Vec<(Option<f64>, Rgba)> = (0..=PARTS)
        .map(|i| {
            let s = f64::from(i) / f64::from(PARTS);
            let t = s.powf(gamma);
            if inverted { (Some(1.0 - t), ramp.at(1.0 - s)) } else { (Some(t), ramp.at(s)) }
        })
        .collect();
    if inverted {
        stops.reverse();
    }
    CustomRamp::new("ArcGIS", RampKind::Sequential, stops).map_or(ramp, |r| Ramp::Custom(Box::new(r)))
}

/// The values a stretch of `v` draws in its ramp's two ends, by the statistics it holds under
/// `stats`; `None` without them, or for a stretch that isn't between two values.
fn bounds(v: &Value, by: &str, stats: &str, custom: [&str; 2], deviations: f64) -> Option<[f64; 2]> {
    let given = || {
        let b = [num_or(v, custom[0], 0.0), num_or(v, custom[1], 0.0)];
        (b[1] > b[0]).then_some(b)
    };
    let s = get(v, stats);
    let of = |k: &str| s.and_then(|s| num(s, k));
    // (A file leaves out a number that is 0.)
    let range = || s.map(|_| [of("min").unwrap_or(0.0), of("max").unwrap_or(0.0)]).filter(|r| r[1] > r[0]);
    match by {
        "Custom" => given(),
        "MinimumMaximum" if flag(v, "useCustomStretchMinMax") => given(),
        "MinimumMaximum" => range(),
        "StandardDeviations" => {
            let ([lo, hi], mean, sd) = (range()?, of("mean").unwrap_or(0.0), of("stddev").filter(|s| *s > 0.0)?);
            Some([(mean - deviations * sd).max(lo), (mean + deviations * sd).min(hi)]).filter(|b| b[1] > b[0])
        }
        "PercentMinimumMaximum" => {
            let s = s?;
            let counts = numbers(s, "histogram");
            let (lo, hi) = (num(s, "limitMin").unwrap_or(0.0), num(s, "limitMax").unwrap_or(0.0));
            let total: f64 = counts.iter().filter(|c| **c > 0.0).sum();
            if counts.len() < 2 || hi <= lo || total <= 0.0 {
                return None;
            }
            let step = (hi - lo) / counts.len() as f64;
            // The middle of the first bin, from an end, that brings the cells past the share.
            let past = |mut bins: Box<dyn Iterator<Item = (usize, &f64)> + '_>, share: f64| {
                let mut sum = 0.0;
                let found = bins.by_ref().find(|(_, c)| {
                    sum += c.max(0.0);
                    sum > share / 100.0 * total
                });
                found.map(|(i, _)| lo + (i as f64 + 0.5) * step)
            };
            let from = past(Box::new(counts.iter().enumerate()), num_or(v, "minPercent", 0.0))?;
            let to = past(Box::new(counts.iter().enumerate().rev()), num_or(v, "maxPercent", 0.0))?;
            (to > from).then_some([from, to])
        }
        _ => None,
    }
}

/// Whether the statistics are of what the view shows.
fn in_view(v: &Value, ctx: &mut Ctx) -> bool {
    ["statsType", "stretchStatsType"].iter().any(|k| word(v, k, STATISTICS, APPROXIMATED, ctx) == "AreaOfView")
}

/// The stretch `v` names, `by` its type: `known` bounds where its statistics give them, else worked out from the
/// raster.
fn stretch(v: &Value, by: &str, known: Option<Stretch>, deviations: f64, ctx: &mut Ctx) -> Stretch {
    let known = known.filter(|_| !in_view(v, ctx));
    match by {
        "None" => Stretch::None,
        "Custom" | "MinimumMaximum" => known.unwrap_or(Stretch::MinMax),
        "StandardDeviations" => known.unwrap_or(Stretch::StandardDeviation { n: deviations.clamp(0.1, 10.0) }),
        "PercentMinimumMaximum" => known.unwrap_or(Stretch::PercentClip {
            low: num_or(v, "minPercent", 0.0).clamp(0.0, 49.0),
            high: num_or(v, "maxPercent", 0.0).clamp(0.0, 49.0),
        }),
        "HistogramEqualize" => Stretch::HistogramEqualize,
        "" => Stretch::MinMax,
        "DefaultFromSource" => {
            ctx.approximated(APPROXIMATED, "the stretch a raster's source asks for, drawn minimum to maximum");
            Stretch::MinMax
        }
        other => {
            ctx.approximated(APPROXIMATED, format!("a raster stretch of type {other:?}, drawn minimum to maximum"));
            Stretch::MinMax
        }
    }
}

fn rgb(v: &Value, gamma: &mut f64, ctx: &mut Ctx) -> (RasterRenderer, Stretch) {
    let deviations = num_or(v, "standardDeviationsParam", 2.0);
    let by = word(v, "stretchType", STRETCHES, APPROXIMATED, ctx);
    let of = |stats: &str, lo: &str, hi: &str| bounds(v, by, stats, [lo, hi], deviations);
    let known = match (
        of("stretchStatsRed", "customStretchMinRed", "customStretchMaxRed"),
        of("stretchStatsGreen", "customStretchMinGreen", "customStretchMaxGreen"),
        of("stretchStatsBlue", "customStretchMinBlue", "customStretchMaxBlue"),
    ) {
        (Some(r), Some(g), Some(b)) => Some(Stretch::custom_bands([r, g, b])),
        _ => None,
    };
    if flag(v, "useGammaStretch") {
        let g = ["gammaR", "gammaG", "gammaB"].map(|k| num_or(v, k, 1.0));
        *gamma = g.iter().sum::<f64>() / 3.0;
        if g.iter().any(|x| (x - *gamma).abs() > 0.01) {
            ctx.approximated(APPROXIMATED, "a gamma for each of a raster's bands, drawn with their mean");
        }
    }
    if ["useRedBand", "useGreenBand", "useBlueBand"].iter().any(|k| get(v, k).and_then(Value::as_bool) == Some(false)) {
        ctx.approximated(APPROXIMATED, "a composite with a color switched off, drawn with all three");
    }
    if flag(v, "useAlphaBand") && num_or(v, "alphaBandIndex", 0.0) != 3.0 {
        ctx.approximated(APPROXIMATED, "a composite see-through by another band than the fourth, drawn by the file's own");
    }
    // (0 where the file has none, 100 as it is.)
    if ![0.0, 100.0].contains(&num_or(v, "saturation", 0.0)) {
        ctx.approximated(APPROXIMATED, "a composite's saturation, not applied");
    }
    if flag(v, "displayBackgroundValue") {
        ctx.approximated(APPROXIMATED, "the background color of a raster's composite, not hidden");
    }
    if flag(v, "invert") {
        ctx.approximated(APPROXIMATED, "an inverted composite, drawn as it is");
    }
    let renderer = RasterRenderer::Rgb { red: band(v, "redBandIndex"), green: band(v, "greenBandIndex"), blue: band(v, "blueBandIndex") };
    (renderer, stretch(v, by, known, deviations, ctx))
}

/// Classes' colours as a ramp that hands each of them out as it is, where it has room for them,
/// and each by its place where it hasn't.
fn handed_out(colours: &[Rgba]) -> (Ramp, BTreeMap<usize, Rgba>) {
    let stops: Vec<(Option<f64>, Rgba)> = colours.iter().map(|c| (None, *c)).collect();
    match CustomRamp::new("ArcGIS classes", RampKind::Qualitative, stops) {
        Ok(r) if colours.len() <= MAX_RAMP_STOPS => (Ramp::Custom(Box::new(r)), BTreeMap::new()),
        _ => (Ramp::default(), colours.iter().copied().enumerate().collect()),
    }
}

fn classify(v: &Value, mask: &mut RasterMask, ctx: &mut Ctx) -> Option<(RasterRenderer, Stretch)> {
    let mut found: Vec<(f64, Rgba, String)> = Vec::new();
    for c in list(v, "classBreaks").iter().take(MAX_CLASSES) {
        if kind(c) == "CIMRasterClassBreak" {
            ctx.seen(c);
        }
        let shown = get(c, "color").and_then(|c| colour(c, ctx)).unwrap_or(Rgba::TRANSPARENT);
        if let Some(b) = super::renderer::number_kept(c, "upperBound") {
            found.push((b, shown, text(c, "label").to_string()));
        }
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.dedup_by(|b, a| a.0 == b.0);
    let last = found.last()?.0;
    if let Some(r) = get(v, "colorRamp") {
        ramp(r, "", ctx);
    }
    // ArcGIS draws no value outside the classes.
    // (A bound is a cell's value, in more digits than the cell may have. Classes all below 0 whose
    // file gives no least value have none.)
    let near = |v: f64| f64::from(v as f32);
    mask.min = num(v, "minimumBreak").or((last >= 0.0).then_some(0.0)).map(|m| m.min(near(m)));
    mask.max = Some(last.max(near(last)));
    let coloured = flag(v, "useExclusionColor") && get(v, "exclusionColor").and_then(|c| colour(c, ctx)).is_some_and(|c| c.a() > 0);
    let excluded = numbers(v, "exclusionValues");
    if coloured && !excluded.is_empty() {
        ctx.approximated(APPROXIMATED, "a color for values excluded from a raster's classes, left clear");
    }
    mask.values.extend(excluded.into_iter().filter(|v| v.is_finite()).take(MAX_CLASSES));
    mask.values.sort_by(f64::total_cmp);
    mask.values.dedup();
    if !list(v, "exclusionRanges").is_empty() {
        ctx.approximated(APPROXIMATED, "ranges of values excluded from a raster's classes, drawn with them");
    }
    if flag(v, "useHillshade") {
        ctx.approximated(APPROXIMATED, "the hillshade under a raster's classes, drawn without");
    }
    if !matches!(word(v, "normalizationType", &["Field", "Log", "PercentOfTotal", "Nothing"], APPROXIMATED, ctx), "" | "Nothing") {
        ctx.approximated(APPROXIMATED, "a raster's classes of normalized values, drawn by the values themselves");
    }
    let colours: Vec<Rgba> = found.iter().map(|f| f.1).collect();
    let (ramp, class_colors) = handed_out(&colours);
    let class_labels = found.iter().enumerate().filter(|(_, f)| !f.2.trim().is_empty()).map(|(i, f)| (i, f.2.clone())).collect();
    let breaks: Vec<f64> = found.iter().map(|f| f.0).collect();
    Some((
        RasterRenderer::Classify { band: 0, method: ClassMethod::Manual, ramp, classes: breaks.len(), breaks, class_labels, class_colors },
        Stretch::None,
    ))
}

fn unique(v: &Value, ctx: &mut Ctx) -> Option<(RasterRenderer, Stretch)> {
    let mut found: Vec<(f64, Rgba, String)> = Vec::new();
    let mut by_name = false;
    // Classes by a field of the raster's attribute table: each takes the cells of its rows there.
    let field = text(v, "fieldName").trim();
    let other = !(field.is_empty() || field.trim_matches(['<', '>']).eq_ignore_ascii_case("value"));
    let cells = match (&ctx.raster, ctx.look.as_mut()) {
        (Some(source), Some(look)) if other => look.cells(source, field),
        _ => None,
    };
    for g in list(v, "groups") {
        if kind(g) == "CIMRasterUniqueValueGroup" {
            ctx.seen(g);
        }
        for c in list(g, "classes").iter().take(MAX_CLASSES) {
            if kind(c) == "CIMRasterUniqueValueClass" {
                ctx.seen(c);
            }
            let shown = get(c, "color").and_then(|c| colour(c, ctx)).unwrap_or(Rgba::TRANSPARENT);
            let shown = if get(c, "visible").and_then(Value::as_bool) == Some(false) { Rgba::TRANSPARENT } else { shown };
            for value in list(c, "values") {
                let of = match (&cells, symbol::number(value)) {
                    (Some(cells), _) => {
                        let written = value.as_str().map_or_else(|| value.to_string(), str::to_string);
                        // (A value of no row is no cell's.)
                        cells.get(&crate::cim::table_value(&written)).cloned().unwrap_or_default()
                    }
                    (None, Some(n)) => vec![n],
                    (None, None) => {
                        by_name = true;
                        Vec::new()
                    }
                };
                for n in of {
                    if found.len() < MAX_CLASSES {
                        found.push((n, shown, text(c, "label").to_string()));
                    } else {
                        ctx.dropped(DROPPED, "raster values past the 65,536th");
                    }
                }
            }
        }
    }
    if let Some(r) = get(v, "colorRamp") {
        ramp(r, "", ctx);
    }
    let rest = get(v, "defaultColor").and_then(|c| colour(c, ctx)).is_some_and(|c| c.a() > 0);
    if rest && flag(v, "isDefaultColorVisible") {
        ctx.approximated(APPROXIMATED, "a color for a raster's other values, left clear");
    }
    if cells.is_none() && (by_name || other) {
        let field: String = field.chars().take(40).collect();
        ctx.dropped(DROPPED, format!("raster classes by the field {field:?} of its attribute table, which isn't found here"));
        if by_name {
            return None;
        }
    }
    // The first class of a value is its own.
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.dedup_by(|b, a| a.0 == b.0);
    if found.is_empty() {
        return None;
    }
    if found.len() > MAX_UNIQUE_VALUES {
        // As classes that each end at their value.
        ctx.approximated(APPROXIMATED, "more than 256 raster values, a value of none of them drawn as the next");
        let colours: Vec<Rgba> = found.iter().map(|f| f.1).collect();
        let (ramp, class_colors) = handed_out(&colours);
        let breaks: Vec<f64> = found.iter().map(|f| f.0).collect();
        let class_labels = found.into_iter().enumerate().filter(|(_, f)| !f.2.trim().is_empty()).map(|(i, f)| (i, f.2)).collect();
        let method = ClassMethod::Manual;
        let renderer = RasterRenderer::Classify { band: 0, method, ramp, classes: breaks.len(), breaks, class_labels, class_colors };
        return Some((renderer, Stretch::None));
    }
    let class_labels = found
        .iter()
        .map(|(n, _, l)| (RasterRenderer::exact_value_key(*n), l.trim().to_string()))
        .filter(|(k, l)| !l.is_empty() && l != k)
        .collect();
    let values = found.into_iter().map(|(n, c, _)| (n, c)).collect();
    Some((RasterRenderer::UniqueValues { band: 0, ramp: Ramp::default(), values, class_labels }, Stretch::None))
}

/// A colour table of the raster's own, with the colours and labels the file gives.
fn table(v: &Value, ctx: &mut Ctx) -> RasterRenderer {
    let values = numbers(v, "values");
    let place = |i: usize| values.get(i).copied().map_or(i, |n| n.clamp(0.0, 65_535.0) as usize);
    let class_colors =
        list(v, "colors").iter().take(MAX_CLASSES).enumerate().filter_map(|(i, c)| Some((place(i), colour(c, ctx)?))).collect();
    let class_labels = list(v, "labels")
        .iter()
        .take(MAX_CLASSES)
        .enumerate()
        .filter_map(|(i, l)| Some((place(i), l.as_str().filter(|l| !l.trim().is_empty())?.to_string())))
        .collect();
    RasterRenderer::Colormap { class_labels, class_colors }
}

fn relief(v: &Value, ctx: &mut Ctx) -> RasterRenderer {
    if !matches!(word(v, "hillShadeType", &["Traditional", "Multidirectional"], APPROXIMATED, ctx), "" | "Traditional") {
        ctx.approximated(APPROXIMATED, "a hillshade lit from several directions, drawn lit from one");
    }
    if flag(v, "useMapIlluminationProperties") {
        ctx.approximated(APPROXIMATED, "a hillshade lit as its scene is, drawn lit as its layer says");
    }
    RasterRenderer::ShadedRelief {
        band: 0,
        ramp: get(v, "colorRamp").and_then(|r| ramp(r, "", ctx)),
        azimuth: num_or(v, "azimuth", 315.0).rem_euclid(360.0),
        altitude: num_or(v, "altitude", 45.0).clamp(0.0, 90.0),
        z_factor: num(v, "ZFactor").unwrap_or(1.0).clamp(0.0001, 10_000.0),
        shadow: 0.0,
        sky: 0.0,
        texture: 0.0,
        fill: 0.0,
        rock: None,
        ambient: None,
        balanced: false,
        shadow_softness: None,
        aerial: 0.0,
        terrain_type: 0.0,
        flats: None,
        generalize: 0.0,
        sun_color: None,
        shadow_color: None,
        adapt: 0.0,
        z_adjust: (word(v, "scalingType", &["None", "Adjusted"], APPROXIMATED, ctx) == "Adjusted")
            .then(|| crate::raster::ZAdjust { factor: num_or(v, "pixelSizeFactor", 0.024), power: num_or(v, "pixelSizePower", 0.664) }),
        tones: None,
    }
}
