//! `share.webScene`'s extruded polygons as closed solids, in binary glTF: zoning envelopes with
//! their tiers, holes and bases, and features whose height can't be used.
use std::collections::HashMap;

use rustgis_data::loss::LossCode;
use rustgis_map::effects::Extrusion;
use serde_json::{Value, json};

use super::block_model::{floats, read_glb};
use super::mesh_session;
use crate::Session;

/// A corner of the places below, in degrees.
const AT: [f64; 2] = [-77.1, 38.88];

fn ring(x0: f64, y0: f64, x1: f64, y1: f64, clockwise: bool) -> Vec<[f64; 2]> {
    let at = |x: f64, y: f64| [AT[0] + x * 1e-5, AT[1] + y * 1e-5];
    let mut r = vec![at(x0, y0), at(x1, y0), at(x1, y1), at(x0, y1), at(x0, y0)];
    if clockwise {
        r.reverse();
    }
    r
}

fn tier(rings: &[Vec<[f64; 2]>], base: Value, height: Value) -> Value {
    json!({"type": "Feature", "geometry": {"type": "Polygon", "coordinates": rings}, "properties": {"base_m": base, "height_m": height}})
}

/// A session with `features` extruded by `height_m` from `base_m`, the map centred on them.
fn standing(features: Value) -> Session {
    let mut s = mesh_session(features);
    let m = s.map_mut();
    m.camera.center = rustgis_geom::lonlat_to_merc(rustgis_geom::Coord::new(AT[0], AT[1]));
    if let Some(l) = m.layers.first_mut() {
        l.extrusion = Some(Extrusion { field: Some("height_m".into()), base_field: Some("base_m".into()), ..Default::default() });
    }
    s
}

fn glb(s: &mut Session, tag: &str) -> (Value, Vec<u8>) {
    let path = std::env::temp_dir().join(format!("rustgis-scene-solids-{tag}-{}.GLB", std::process::id()));
    let made = s.run("share.webScene", &json!({"path": path}));
    let bytes = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    made.unwrap();
    read_glb(&bytes.unwrap())
}

/// The corners of every triangle of the scene.
fn triangles(doc: &Value, bin: &[u8]) -> Vec<[[f32; 3]; 3]> {
    let mut out = Vec::new();
    for prim in doc["meshes"].as_array().unwrap().iter().flat_map(|m| m["primitives"].as_array().unwrap()) {
        let pos = floats(doc, bin, prim["attributes"]["POSITION"].as_u64().unwrap());
        let idx = &doc["accessors"][prim["indices"].as_u64().unwrap() as usize];
        let view = &doc["bufferViews"][idx["bufferView"].as_u64().unwrap() as usize];
        let (off, len) = (view["byteOffset"].as_u64().unwrap() as usize, view["byteLength"].as_u64().unwrap() as usize);
        let at = |c: &[u8]| {
            let i = u32::from_le_bytes(c.try_into().unwrap()) as usize * 3;
            [pos[i], pos[i + 1], pos[i + 2]]
        };
        out.extend(bin[off..off + len].chunks(12).map(|t| [at(&t[..4]), at(&t[4..8]), at(&t[8..])]));
    }
    out
}

/// The volume the triangles close, positive when they face outward. Every side of a triangle is
/// checked to be met by one running the other way: no gap, and no face turned against the next.
fn volume(tris: &[[[f32; 3]; 3]]) -> f64 {
    let mut sides: HashMap<[[u32; 3]; 2], i64> = HashMap::new();
    for t in tris {
        for k in 0..3 {
            // Adding zero makes a -0 the 0 it equals.
            let (a, b) = (t[k].map(|v| (v + 0.0).to_bits()), t[(k + 1) % 3].map(|v| (v + 0.0).to_bits()));
            *sides.entry([a, b]).or_default() += 1;
            *sides.entry([b, a]).or_default() -= 1;
        }
    }
    assert!(sides.values().all(|n| *n == 0), "the mesh is open or a face is turned");
    tris.iter()
        .map(|t| {
            let [a, b, c] = t.map(|p| p.map(f64::from));
            (a[0] * (b[1] * c[2] - b[2] * c[1]) + a[1] * (b[2] * c[0] - b[0] * c[2]) + a[2] * (b[0] * c[1] - b[1] * c[0])) / 6.0
        })
        .sum()
}

/// The area of `rings` (an outer one, then its holes) in the scene's metres.
fn area(s: &Session, rings: &[Vec<[f64; 2]>]) -> f64 {
    let c = s.map().center_lonlat();
    let (o, k) = (rustgis_geom::lonlat_to_merc(c), c.y.to_radians().cos());
    let one = |r: &Vec<[f64; 2]>| {
        let p: Vec<(f64, f64)> = r
            .iter()
            .map(|p| rustgis_geom::lonlat_to_merc(rustgis_geom::Coord::new(p[0], p[1])))
            .map(|q| ((q.x - o.x) * k, (q.y - o.y) * k))
            .collect();
        (p.windows(2).map(|w| w[0].0 * w[1].1 - w[1].0 * w[0].1).sum::<f64>() / 2.0).abs()
    };
    one(&rings[0]) - rings[1..].iter().map(one).sum::<f64>()
}

#[test]
fn a_two_tier_envelope_with_a_hole_is_closed_solids_of_its_volume_facing_outward() {
    for (outer, hole) in [(false, true), (true, false), (false, false), (true, true)] {
        let low = [ring(0.0, 0.0, 60.0, 40.0, outer), ring(20.0, 10.0, 30.0, 25.0, hole)];
        let high = [ring(5.0, 5.0, 55.0, 35.0, outer), ring(18.0, 8.0, 32.0, 27.0, hole)];
        let tiers = [(&low, 0.0, 10.5), (&high, 10.5, 7.25)];
        // Each tier by itself, then the two in one scene.
        for some in [&tiers[..1], &tiers[1..], &tiers[..]] {
            let mut s = standing(some.iter().map(|(r, b, h)| tier(&r[..], json!(b), json!(h))).collect());
            let (doc, bin) = glb(&mut s, &format!("tiers-{outer}-{hole}-{}-{}", some.len(), some[0].1));
            assert!(doc["buffers"][0].get("uri").is_none(), "the buffer is the binary chunk");
            let tris = triangles(&doc, &bin);
            let want: f64 = some.iter().map(|(r, _, h)| area(&s, &r[..]) * h).sum();
            let got = volume(&tris);
            assert!((got / want - 1.0).abs() < 1e-6, "{got} m³, not {want}");
            let y = |pick: fn(f32, f32) -> f32, from: f32| tris.iter().flatten().map(|p| p[1]).fold(from, pick);
            let last = some[some.len() - 1];
            assert_eq!((f64::from(y(f32::min, f32::MAX)), f64::from(y(f32::max, f32::MIN))), (some[0].1, last.1 + last.2));
            // Metres from the map's centre, which the file gives.
            let origin = s.map().center_lonlat();
            assert_eq!(doc["extras"]["origin"], json!([origin.x, origin.y]));
        }
    }
}

#[test]
fn the_zoning_envelopes_tool_makes_a_layer_whose_scene_stands_from_base_to_top() {
    let mut s = mesh_session(json!([
        {"type": "Feature", "properties": {"zone": "A"}, "geometry": {"type": "Polygon", "coordinates": [ring(0.0, 0.0, 60.0, 80.0, false)]}},
        {"type": "Feature", "properties": {"zone": "A"}, "geometry": {"type": "Polygon", "coordinates": [ring(60.0, 0.0, 120.0, 80.0, false)]}}
    ]));
    let rules =
        "district,front,side,rear,max_height,stepback_height,stepback_front,stepback_side,stepback_rear\nA,10,10,10,60,35,10,10,10\n";
    s.run("layer.addDataText", &json!({"fileName": "rules.csv", "text": rules})).unwrap();
    let params = json!({"input": "Mesh", "districtField": "zone", "rules": "rules", "output": "Envelopes"});
    s.run("gp.run", &json!({"tool": "zoningEnvelopes", "params": params})).unwrap();
    s.map_mut().camera.center = rustgis_geom::lonlat_to_merc(rustgis_geom::Coord::new(AT[0], AT[1]));
    s.map_mut().layers.iter_mut().for_each(|l| l.visible = l.name == "Envelopes");
    let ds = s.map().layer_by_name("Envelopes").unwrap().dataset.clone();
    let of = |row: usize, field: &str| ds.value(row, ds.field_index(field).unwrap()).as_f64().unwrap();
    let rows = ds.features.len();
    assert_eq!(rows, 4, "two tiers a parcel");
    let mark = s.notice_mark();
    let (doc, bin) = glb(&mut s, "tool");
    assert!(!s.notices_since(mark).iter().any(|n| n.loss().is_some()), "{:?}", s.notices_since(mark));
    let tris = triangles(&doc, &bin);
    let top = tris.iter().flatten().map(|p| p[1]).fold(f32::MIN, f32::max);
    let highest = (0..rows).map(|r| of(r, "top_m")).fold(f64::MIN, f64::max);
    assert!((f64::from(top) - highest).abs() < 1e-5, "{top}, not {highest}");
    assert!((highest - 60.0 * 0.3048).abs() < 1e-6);
    let want: f64 = (0..rows)
        .map(|r| {
            let Some(rustgis_data::Geometry::Polygon(polys)) = ds.features.geometry(r) else { panic!("a polygon") };
            let to = ds.drawn_conversion().unwrap();
            let rings: Vec<Vec<[f64; 2]>> = polys[0]
                .iter()
                .map(|ring| {
                    let g = rustgis_data::Geometry::Line(vec![ring.clone()]);
                    let lonlat = rustgis_data::Dataset::converted_to_lonlat(&to, &g).unwrap().into_owned();
                    let rustgis_data::Geometry::Line(parts) = lonlat else { panic!("a line") };
                    parts[0].iter().map(|c| [c.x, c.y]).collect()
                })
                .collect();
            area(&s, &rings) * (of(r, "top_m") - of(r, "base_m"))
        })
        .sum();
    let got = volume(&tris);
    assert!((got / want - 1.0).abs() < 1e-6, "{got} m³, not {want}");
}

#[test]
fn heights_and_bases_that_cant_be_used_are_counted_and_clean_ones_say_nothing() {
    let lot = |i: f64| [ring(i * 20.0, 0.0, i * 20.0 + 10.0, 10.0, false)];
    let said = |s: &Session| -> Vec<String> {
        s.notices.iter().filter(|n| n.loss() == Some(LossCode::AssumedExtrusionHeight)).map(|n| n.text.to_string()).collect()
    };
    let mut s = standing(json!([
        tier(&lot(0.0), json!(0.0), json!(5.0)),
        tier(&lot(1.0), json!(0.0), Value::Null),
        tier(&lot(2.0), json!(0.0), json!(-3.0)),
        tier(&lot(3.0), Value::Null, json!(5.0)),
        {"type": "Feature", "geometry": null, "properties": {"base_m": null, "height_m": null}}
    ]));
    let (doc, bin) = glb(&mut s, "heightless");
    // The two without a height are still there, flat: two triangles each beside two boxes of 12.
    assert_eq!(triangles(&doc, &bin).len(), 12 * 2 + 2 * 2);
    let rest = "one that is no number took the layer's constant, 0 m, and one below 0 took 0 m";
    assert_eq!(
        said(&s),
        [
            format!("2 feature(s) of 'Mesh' have no usable extrusion height in 'height_m': {rest}"),
            format!("1 feature(s) of 'Mesh' have no usable extrusion base in 'base_m': {rest}"),
        ]
    );
    // A height of 0 is a height, and a layer raised by a constant has no field to miss.
    let mut clean = standing(json!([tier(&lot(0.0), json!(0.0), json!(5.0)), tier(&lot(1.0), json!(5.0), json!(0.0))]));
    glb(&mut clean, "heights-clean");
    assert_eq!(said(&clean), Vec::<String>::new());
    if let Some(l) = clean.map_mut().layers.first_mut() {
        l.extrusion = Some(Extrusion { height: 9.0, ..Default::default() });
    }
    glb(&mut clean, "heights-constant");
    assert_eq!(said(&clean), Vec::<String>::new());
}
