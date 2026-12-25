use super::*;
use rustgis_data::GeometryType;
use std::collections::BTreeMap;

fn walk<'v>(v: &'v Value, out: &mut Vec<&'v Value>) {
    let mut stack = vec![v];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(o) => {
                out.push(v);
                stack.extend(o.values());
            }
            Value::Array(a) => stack.extend(a),
            _ => {}
        }
    }
}

fn geometry(v: &Value) -> GeometryType {
    let mut all = Vec::new();
    walk(v, &mut all);
    // The first of the renderer's own symbols (walked last pushed first: any).
    for o in v.as_object().unwrap().values() {
        let mut s = Vec::new();
        walk(o, &mut s);
        for r in s.iter().filter(|r| kind(r) == "CIMSymbolReference") {
            match kind(&r["symbol"]) {
                "CIMPolygonSymbol" => return GeometryType::Polygon,
                "CIMLineSymbol" => return GeometryType::Polyline,
                "CIMPointSymbol" => return GeometryType::Point,
                _ => {}
            }
        }
    }
    GeometryType::Point
}

#[test]
#[ignore]
fn reads_the_corpus() {
    let text = std::fs::read_to_string(std::env::var("CIM_DOCS").unwrap()).unwrap();
    let mut images = |s: &str, _: Option<&crate::qgis::SvgColours>| {
        Ok::<_, (&'static str, bool)>((s.trim_start_matches("base64:").to_string(), 1.0f32, false))
    };
    let mut notes: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut unread: BTreeMap<String, usize> = BTreeMap::new();
    let (mut n, mut clean, mut rasters, mut raster_none) = (0, 0, 0, 0);
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let doc: Value = serde_json::from_str(line).unwrap();
        let mut all = Vec::new();
        walk(&doc["doc"], &mut all);
        for l in all {
            let r = &l["renderer"];
            let raster = kind(&l["colorizer"]).starts_with("CIMRaster");
            if !kind(r).ends_with("Renderer") && !raster {
                continue;
            }
            let mut report = Report::default();
            let mut ctx = Ctx::new("", &mut images, &mut report);
            let mut style = Style::default();
            let root = if raster { &l["colorizer"] } else { r };
            let g = geometry(root);
            if raster {
                rasters += 1;
                super::raster::read(root, &mut style, &mut ctx);
                raster_none += usize::from(style.raster.is_none());
            } else {
                super::renderer::read_layer(l, g, &mut style, &mut ctx);
                assert!(style.renderer.is_some() || style.heat.is_some(), "{}", kind(r));
            }
            let mut under = Vec::new();
            walk(root, &mut under);
            for u in under {
                if !kind(u).is_empty() && !ctx.was_seen(u) {
                    *unread.entry(kind(u).to_string()).or_default() += 1;
                }
            }
            n += 1;
            *kinds.entry(kind(root).to_string()).or_default() += 1;
            clean += usize::from(report.notes.is_empty());
            for t in &report.notes {
                let e = notes.entry(format!("{:?} {}", t.kind, t.text)).or_default();
                e.0 += 1;
            }
            if let Some(r) = &style.renderer {
                out.push(serde_json::json!({"file": doc["file"], "geometry": format!("{g:?}"), "renderer": r, "strokes": style.line_strokes, "fills": style.fill_layers, "levels": style.stroke_levels, "name": l["name"], "source": kind(root)}));
            }
        }
    }
    println!("{n} layers, {clean} without a note, {rasters} rasters, {raster_none} not read; {kinds:?}");
    let mut notes: Vec<_> = notes.into_iter().collect();
    notes.sort_by_key(|n| std::cmp::Reverse(n.1));
    for (t, c) in notes {
        println!("{:6} {t}", c.0);
    }
    println!("unread {unread:?}");
    if let Ok(to) = std::env::var("CIM_OUT") {
        std::fs::write(to, out.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n")).unwrap();
    }
}
