//! One ITEMS.CONTENT object at a time. Symbol and ramp types follow the
//! Esri CIM v2/v3 symbol and colour specifications, as for layer documents.
use super::{Coverage, Resources, Style, document, renderer};
use crate::{
    color::{CustomRamp, RampKind},
    qgis::Report,
};
use rustgis_data::GeometryType;

pub enum Swatch {
    Symbol(GeometryType, Box<Style>),
    Ramp(CustomRamp),
}

/// Parse only one bounded item. A library never needs its own tree of all symbols.
pub fn swatch(bytes: &[u8], name: &str, resources: Resources, report: &mut Report) -> Result<Swatch, String> {
    document::parse(bytes, |root| {
        let mut c = Coverage { reference_scale: false, name: name.to_owned(), report, resources, placements: Default::default() };
        let geometry = match root.kind() {
            "CIMLineSymbol" => GeometryType::Polyline,
            "CIMPointSymbol" => GeometryType::Point,
            "CIMPolygonSymbol" => GeometryType::Polygon,
            "CIMLinearContinuousColorRamp" | "CIMMultipartColorRamp" => {
                let parts = if root.kind() == "CIMMultipartColorRamp" {
                    let weights = root.list("weights");
                    if weights.is_empty() || (weights.len() == root.list("colorRamps").len() && weights.iter().all(|w| w.num() == Some(1.)))
                    {
                        c.rest(root, &["colorRamps", "weights"]);
                    } else {
                        c.rest(root, &["colorRamps"]);
                    }
                    root.list("colorRamps")
                } else {
                    vec![root]
                };
                let mut stops = Vec::new();
                let mut lab = false;
                let count = parts.len() as f64;
                for (i, part) in parts.into_iter().enumerate() {
                    super::check()?;
                    if part.kind() != "CIMLinearContinuousColorRamp" || stops.len() >= 256 {
                        return Err("unsupported ramp".into());
                    }
                    let space = part.get("colorSpace");
                    if space.get("url").text() == "CIELAB" {
                        lab = true;
                        c.rest(space, &["url"]);
                        c.rest(part, &["fromColor", "toColor", "colorSpace"]);
                    } else {
                        c.rest(part, &["fromColor", "toColor"]);
                    }
                    for key in ["fromColor", "toColor"] {
                        let color = part.get(key);
                        lab |= color.kind() == "CIMLABColor";
                        if !matches!(color.kind(), "CIMLABColor" | "CIMRGBColor" | "CIMGrayColor" | "CIMHSVColor" | "CIMCMYKColor") {
                            return Err("unsupported colour space".into());
                        }
                        let ink = renderer::colour(color, &mut c);
                        // CustomRamp permits equal positions. Keep both colours
                        // at a sharp boundary, and a shared endpoint just once.
                        let position = (i + usize::from(key == "toColor")) as f64 / count;
                        let stop = (Some(position), ink);
                        if stops.last() != Some(&stop) {
                            stops.push(stop);
                        }
                    }
                }
                let ramp = CustomRamp::new(name, RampKind::Sequential, stops)?;
                if lab {
                    c.lost(rustgis_data::loss::LossCode::ApproximatedArcgisSymbol, "Lab ramp interpolated in RGB");
                }
                return Ok(Swatch::Ramp(ramp));
            }
            _ => return Err("unsupported style item".into()),
        };
        let mut style = Style::default();
        style.renderer = renderer::single(root, &mut c, &mut style)?.ok_or("no usable ink").map(Some)?;
        Ok(Swatch::Symbol(geometry, Box::new(style)))
    })
}
