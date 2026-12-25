//! Throwaway: draws each distinct look of a JSON-lines file of renderers as a swatch.
use rustgis_data::{Dataset, GeometryType, geometry::Geometry};
use rustgis_geom::Coord;
use rustgis_map::{Basemap, Camera, Map, Renderer};
use rustgis_render::{Backend, RenderOutput, View, render_backend};
use serde_json::Value;

type Look = (rustgis_map::Symbol, Vec<rustgis_map::LineStroke>, Vec<rustgis_map::fills::FillLayer>);

fn main() {
    let mut a = std::env::args().skip(1);
    let (path, geometry, from, out) =
        (a.next().unwrap(), a.next().unwrap(), a.next().unwrap().parse::<usize>().unwrap(), a.next().unwrap());
    let (cw, ch, cols, rows, ppp) = (75.0, 50.0, 12usize, 9usize, 1.5);
    let mut seen = std::collections::HashSet::new();
    let mut looks: Vec<(Look, String)> = Vec::new();
    for line in std::fs::read_to_string(path).unwrap().lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        if v["geometry"] != geometry.as_str() {
            continue;
        }
        let r: Renderer = serde_json::from_value(v["renderer"].clone()).unwrap();
        let strokes: Vec<rustgis_map::LineStroke> = serde_json::from_value(v["strokes"].clone()).unwrap();
        let fills: Vec<rustgis_map::fills::FillLayer> = serde_json::from_value(v["fills"].clone()).unwrap();
        let mut all: Vec<Look> = Vec::new();
        match r {
            Renderer::Single(s) => all.push((s, strokes, fills)),
            Renderer::Unique { classes, mut class_strokes, mut class_fills, .. } => {
                for (k, s) in classes {
                    all.push((s, class_strokes.remove(&k).unwrap_or_default(), class_fills.remove(&k).unwrap_or_default()));
                }
            }
            Renderer::Graduated { symbols, mut class_strokes, mut class_fills, .. } => {
                for (i, s) in symbols.into_iter().enumerate() {
                    all.push((s, class_strokes.remove(&i).unwrap_or_default(), class_fills.remove(&i).unwrap_or_default()));
                }
            }
            _ => {}
        }
        // The looks of a file that differ by more than colour.
        for l in all {
            let shape = |v: Value| {
                fn strip(v: Value) -> Value {
                    match v {
                        Value::Object(o) => Value::Object(
                            o.into_iter()
                                .filter(|(k, _)| !matches!(k.as_str(), "color" | "fill" | "stroke" | "outline" | "color2") || true)
                                .map(|(k, v)| (k, strip(v)))
                                .collect(),
                        ),
                        Value::Array(a) => Value::Array(a.into_iter().map(strip).collect()),
                        v => v,
                    }
                }
                strip(v).to_string()
            };
            let plain =
                l.1.is_empty() && l.2.is_empty() && !matches!(l.0.marker, rustgis_map::Marker::Picture(_) | rustgis_map::Marker::Char(_));
            let key =
                if plain { format!("{:?}{}{}", l.0.marker, l.0.size, l.0.stroke_width) } else { shape(serde_json::to_value(&l).unwrap()) };
            if seen.insert(key) {
                looks.push((l, v["file"].as_str().unwrap_or("").to_string()));
            }
        }
    }
    println!("{} looks", looks.len());
    let mut m = Map::new("swatches");
    m.basemap = Basemap::Blank;
    let d = 111_319.490_793;
    for (i, ((s, strokes, fills), file)) in looks.into_iter().skip(from).take(cols * rows).enumerate() {
        println!(
            "{} r{} c{} {} {}",
            from + i,
            i / cols,
            i % cols,
            file.rsplit('/').next().unwrap_or(""),
            if std::env::var_os("SAY").is_some() {
                format!("{s:?} {strokes:?} {fills:?}").chars().take(600).collect()
            } else {
                String::new()
            }
        );
        let g: GeometryType = serde_json::from_value(Value::from(geometry.clone())).unwrap();
        let mut ds = Dataset::new(format!("l{i}"), g, vec![]);
        let (x, y) = ((i % cols) as f64 * cw, -((i / cols) as f64) * ch);
        let c = |px: f64, py: f64| Coord { x: (x + px) / d, y: (y - py) / d };
        ds.push(
            Some(match g {
                GeometryType::Point => Geometry::Point(c(cw / 2.0, ch / 2.0)),
                GeometryType::Polyline => Geometry::Line(vec![vec![c(8.0, 38.0), c(30.0, 12.0), c(48.0, 34.0), c(67.0, 14.0)]]),
                _ => Geometry::Polygon(vec![vec![vec![
                    c(8.0, 8.0),
                    c(66.0, 8.0),
                    c(66.0, 42.0),
                    c(40.0, 42.0),
                    c(30.0, 28.0),
                    c(8.0, 42.0),
                    c(8.0, 8.0),
                ]]]),
            }),
            vec![],
        );
        let id = m.add_dataset(ds);
        let l = m.layer_mut(id).unwrap();
        l.renderer = Renderer::Single(s);
        l.line_strokes = strokes;
        l.fill_layers = fills;
    }
    let (w, h) = (cw * cols as f64, ch * rows as f64);
    let center = Coord { x: w / 2.0, y: -h / 2.0 };
    let view =
        View { width: w, height: h, pixels_per_point: ppp, camera: Camera { center, res: 1.0, bearing: 0.0, pitch: 0.0 }, sky: false };
    let Some(RenderOutput::Cpu(r)) = render_backend(&mut m, &view, Backend::Cpu) else { panic!("no frame") };
    r.pixmap.save_png(out).unwrap();
}
