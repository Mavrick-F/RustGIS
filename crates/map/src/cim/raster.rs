//! CIM v2/v3 raster colorizers (https://github.com/Esri/cim-spec).
//! Translate only settings represented in the existing saved raster style.
use super::{Coverage, Item, check, renderer::colour};
use crate::{
    Ramp, Rgba,
    raster::{MAX_UNIQUE_VALUES, RasterRenderer as Render, RasterStyle, Resampling, Stretch},
    symbology::ClassMethod,
};
use rustgis_data::loss::LossCode::DroppedArcgisSetting as DROP;
use std::collections::BTreeMap;

fn number(v: Item<'_>) -> Option<f64> {
    v.num().or_else(|| v.text().trim().parse().ok()).filter(|n| (*n as f32).is_finite())
}

fn band(v: Item<'_>, key: &str, c: &mut Coverage<'_>) -> usize {
    let b = v.get(key);
    if !b.present() {
        return 0;
    }
    if let Some(i) = b.num().filter(|i| i.fract() == 0. && (0.0..4096.).contains(i)) {
        return i as usize;
    }
    c.lost(DROP, key);
    0
}

fn stretch(v: Item<'_>, c: &mut Coverage<'_>) -> Stretch {
    let key = v.get("stretchType");
    if key.text() == "Custom" {
        let lo = v.get("customStretchMin");
        let hi = v.get("customStretchMax");
        let low = if lo.present() { number(lo) } else { Some(0.) };
        let high = if hi.present() { number(hi) } else { Some(0.) };
        if let (Some(a), Some(b)) = (low, high)
            && a < b
        {
            return Stretch::custom(a, b);
        }
    } else {
        for k in ["customStretchMin", "customStretchMax"] {
            c.omitted(k, v.get(k));
        }
        match key.text() {
            "None" => return Stretch::None,
            "MinimumMaximum" => return Stretch::MinMax,
            "" if !key.present() => return Stretch::MinMax,
            _ => {}
        }
    }
    c.lost(DROP, "stretchType");
    Stretch::MinMax
}

fn classify(v: Item<'_>, style: &mut RasterStyle, c: &mut Coverage<'_>) -> Result<Option<Render>, String> {
    let mut breaks = Vec::new();
    let mut class_colors = BTreeMap::new();
    let mut class_labels = BTreeMap::new();
    let minimum = v.get("minimumBreak");
    let min = number(minimum);
    if minimum.present() && min.is_none() {
        c.lost(DROP, "minimumBreak")
    }
    for row in v.list("classBreaks") {
        check()?;
        let upper = row.get("upperBound");
        // CIM omits numeric defaults, including an upper bound of zero.
        let limit = if upper.present() { number(upper) } else { Some(0.) };
        let Some(x) = limit.filter(|x| breaks.len() < 1000 && breaks.last().is_none_or(|last| x > last) && min.is_none_or(|m| *x >= m))
        else {
            c.omitted("classBreaks", row);
            continue;
        };
        c.rest(row, &["upperBound", "color", "label"]);
        let label = row.get("label").text();
        if !label.is_empty() {
            class_labels.insert(breaks.len(), label.to_owned());
        }
        class_colors.insert(breaks.len(), colour(row.get("color"), c));
        breaks.push(x);
    }
    for item in v.list("exclusionValues") {
        check()?;
        if let Some(x) = number(item).filter(|_| style.mask.values.len() < 1000) {
            style.mask.values.push(x)
        } else {
            c.lost(DROP, "exclusionValues")
        }
    }
    style.mask.values.sort_by(f64::total_cmp);
    style.mask.values.dedup();
    let Some(&last) = breaks.last() else { return Ok(None) };
    style.mask.min = min.or_else(|| breaks.first().filter(|b| **b >= 0.).map(|_| 0.)).map(|m| m.min(f64::from(m as f32)));
    style.mask.max = Some(last.max(f64::from(last as f32)));
    Ok(Some(Render::Classify {
        band: band(v, "bandIndex", c),
        method: ClassMethod::Manual,
        ramp: Ramp::gray(),
        classes: breaks.len(),
        breaks,
        class_labels,
        class_colors,
    }))
}

fn unique(v: Item<'_>, c: &mut Coverage<'_>) -> Result<Option<Render>, String> {
    let field = v.get("fieldName").text().trim_matches(['<', '>']);
    if !field.is_empty() && !field.eq_ignore_ascii_case("value") {
        c.lost(DROP, "fieldName");
        for group in v.list("groups") {
            check()?;
            c.omitted("groups", group)
        }
        return Ok(None);
    }
    let mut values = Vec::new();
    let mut class_labels = BTreeMap::new();
    for group in v.list("groups") {
        check()?;
        c.rest(group, &["classes"]);
        for row in group.list("classes") {
            check()?;
            c.rest(row, &["values", "color", "label", "visible"]);
            let mut color = colour(row.get("color"), c);
            if !row.get("visible").enabled() && color.a() != 0 {
                c.lost(DROP, "hidden class color");
                color = Rgba::TRANSPARENT;
            }
            let original = row.get("label").text();
            let label: String = original.chars().take(100).collect();
            if label.len() < original.len() {
                c.lost(DROP, "label")
            }
            let keys = row.list("values");
            if keys.is_empty() {
                c.lost(DROP, "classes")
            }
            for item in keys {
                check()?;
                let Some(x) = number(item).filter(|n| {
                    n.fract() == 0. && f64::from(*n as f32) == *n && values.len() < MAX_UNIQUE_VALUES && !values.iter().any(|(x, _)| x == n)
                }) else {
                    c.lost(DROP, "values");
                    continue;
                };
                values.push((x, color));
                if !label.is_empty() {
                    // A single label can be shared by 256 cells. Bound its expansion.
                    class_labels.insert(Render::exact_value_key(x), label.clone());
                }
            }
        }
    }
    values.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok((!values.is_empty()).then(|| Render::UniqueValues { band: band(v, "bandIndex", c), ramp: Ramp::gray(), values, class_labels }))
}

pub(super) fn read(v: Item<'_>, c: &mut Coverage<'_>) -> Result<Option<RasterStyle>, String> {
    if !v.present() {
        return Ok(None);
    }
    let mut style = RasterStyle::placeholder();
    style.stretch = Stretch::None;
    let mut used = vec!["resamplingType"];
    let renderer = match v.kind() {
        "CIMRasterClassifyColorizer" => {
            used.extend(["classBreaks", "minimumBreak", "exclusionValues", "bandIndex"]);
            classify(v, &mut style, c)?
        }
        "CIMRasterUniqueValueColorizer" => {
            used.extend(["groups", "fieldName", "bandIndex"]);
            unique(v, c)?
        }
        "CIMRasterRGBColorizer" | "CIMRasterStretchColorizer" => {
            used.extend(["stretchType", "customStretchMin", "customStretchMax"]);
            style.stretch = stretch(v, c);
            if v.kind() == "CIMRasterRGBColorizer" {
                used.extend(["redBandIndex", "greenBandIndex", "blueBandIndex"]);
                Some(Render::Rgb {
                    red: band(v, "redBandIndex", c),
                    green: band(v, "greenBandIndex", c),
                    blue: band(v, "blueBandIndex", c),
                })
            } else {
                used.extend(["bandIndex", "invert"]);
                Some(Render::Stretch { band: band(v, "bandIndex", c), ramp: Ramp::gray(), invert: v.get("invert").is_true() })
            }
        }
        "CIMRasterColorMapColorizer" => Some(Render::colormap()),
        _ => {
            c.omitted("colorizer", v);
            return Ok(None);
        }
    };
    c.rest(v, &used);
    let Some(renderer) = renderer else {
        c.lost(DROP, "colorizer");
        return Ok(None);
    };
    style.renderer = renderer;
    let sampling = v.get("resamplingType");
    match sampling.text() {
        "BilinearInterpolation" => style.resampling = Resampling::Bilinear,
        "NearestNeighbor" => {}
        _ if sampling.present() => c.lost(DROP, "resamplingType"),
        _ => {}
    }
    Ok(Some(style))
}
