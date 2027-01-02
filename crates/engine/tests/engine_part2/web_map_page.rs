//! The page `share.webMap` writes, and the files of `share.webLayer`: the fields they hold, and
//! clicks on the page, its own script run by Node. Without Node the clicks are
//! skipped; GitHub's runners have it.

use super::common::{new_session, temp_dir::Dir};
use rustgis_data::loss::LossCode;
use rustgis_data::{Coord, Dataset, Field, FieldType, Geometry, GeometryType, Value as Cell};
use rustgis_engine::{Project, Session};
use serde::Deserialize;
use serde_json::{Value, json};

/// What the page's script needs of a browser, in a window of 800 × 600.
const BROWSER: &str = r#"
const made={},node=()=>({style:{},firstChild:{},appendChild(){},setPointerCapture(){},getContext:()=>new Proxy({},{get:()=>()=>{},set:()=>true})});
globalThis.document={getElementById:id=>made[id]=made[id]||node(),createElement:node};
globalThis.innerWidth=800;globalThis.innerHeight=600;
"#;

/// A click at a longitude and latitude, moved down by some pixels: the `name` in the pop-up, or "".
const CLICK: &str = r#"
cx=0;cy=0;res=500;
const click=([lon,lat,down])=>{const [x,y]=merc(lon,lat),e={button:0,pointerId:1,pointerType:'mouse',clientX:sx(x),clientY:sy(y)+down};
cv.onpointerdown(e);cv.onpointerup(e);const pop=made.pop;return pop.style.display==='block'?pop.innerHTML.split('name: ')[1]:''};
"#;

fn ring(x: f64, y: f64, half: f64) -> Vec<Coord> {
    [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)].map(|(i, j)| Coord::new(x + i * half, y + j * half)).to_vec()
}

fn row(y: f64) -> Vec<Coord> {
    vec![Coord::new(-2.0, y), Coord::new(0.0, y)]
}

#[test]
fn a_click_on_a_shared_web_map_finds_the_feature_drawn_there() {
    match std::process::Command::new("node").arg("--version").output() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipped: node isn't installed");
            return;
        }
        node => assert!(node.unwrap().status.success()),
    }
    let mut s = new_session(Project::default());
    let layers = [
        (
            GeometryType::Polygon,
            vec![
                ("zone", Geometry::Polygon(vec![vec![ring(1.0, 0.0, 0.6), ring(1.0, 0.0, 0.3)]])),
                ("zones", Geometry::Polygon(vec![vec![ring(1.0, 1.2, 0.4), ring(1.0, 1.2, 0.2)], vec![ring(1.0, -1.2, 0.4)]])),
                // Parts that overlap, which the page leaves unfilled there.
                ("crossed", Geometry::Polygon(vec![vec![ring(-1.0, -2.2, 0.3)], vec![ring(-0.6, -2.2, 0.3)]])),
                ("grove", Geometry::Polygon(vec![vec![ring(-1.0, 0.0, 0.2)]])),
                ("upper", Geometry::Polygon(vec![vec![ring(1.3, -1.2, 0.3)]])),
            ],
        ),
        (
            GeometryType::Polyline,
            vec![
                ("road", Geometry::Line(vec![row(1.0)])),
                // About 4 pixels from the road, and drawn after it.
                ("track", Geometry::Line(vec![row(1.02)])),
                // The same line drawn twice, the second time from its other end.
                ("out", Geometry::Line(vec![vec![Coord::new(-0.1, 1.999), Coord::new(0.1, 2.003)]])),
                ("back", Geometry::Line(vec![vec![Coord::new(0.1, 2.003), Coord::new(-0.1, 1.999)]])),
                // With a part of one vertex, which draws nothing, over the polygon "zone".
                ("rivers", Geometry::Line(vec![row(-1.0), row(-1.4), vec![Coord::new(1.45, 0.0)]])),
            ],
        ),
        (GeometryType::Point, vec![("trees", Geometry::MultiPoint(vec![Coord::new(-1.0, 0.0), Coord::new(-2.0, 0.0)]))]),
        (GeometryType::Point, vec![("well", Geometry::Point(Coord::new(0.0, 0.0)))]),
    ];
    for (kind, features) in layers {
        let mut ds = Dataset::new("Layer", kind, vec![Field::new("name", FieldType::Text)]);
        for (name, shape) in features {
            ds.push(Some(shape), vec![Cell::Text(name.into())]);
        }
        s.map_mut().add_dataset(ds);
    }
    let dir = Dir::new("web-map-click");
    let out = dir.0.join("map.html");
    s.run("share.webMap", &json!({"path": &out})).unwrap();
    let page = std::fs::read_to_string(&out).unwrap();
    let script = page.split_once("<script>").and_then(|(_, rest)| rest.split_once("</script>")).unwrap().0;

    // Longitude, latitude, pixels down from there, and the feature a click finds.
    let clicks = [
        (0.0, 0.0, 0, "well"),
        (-1.0, 1.0, 0, "road"),
        (-1.0, 1.0, 5, "road"),
        (-1.0, 1.0, 20, ""),
        (-1.0, 1.02, 0, "track"),
        (-1.0, -1.0, 0, "rivers"),
        (-1.0, -1.4, 0, "rivers"),
        // Past the end of the line, on its way.
        (0.2, 1.0, 0, ""),
        (-1.0, 0.0, 0, "trees"),
        (-2.0, 0.0, 0, "trees"),
        (-0.85, 0.0, 0, "grove"),
        // Between the two points.
        (-1.5, 0.0, 0, ""),
        (1.45, 0.0, 0, "zone"),
        // Nearer a polygon, but in reach of the point in the layer over it.
        (-0.97, 0.0, 0, "trees"),
        (1.0, 0.0, 0, ""),
        (1.0, 1.5, 0, "zones"),
        (1.0, 1.2, 0, ""),
        (0.8, -1.2, 0, "zones"),
        (-1.2, -2.2, 0, "crossed"),
        (-0.8, -2.2, 0, ""),
        (0.0, 2.0, 0, "back"),
        // Where two polygons overlap, the one drawn on top.
        (1.2, -1.2, 0, "upper"),
    ];
    let at: Vec<_> = clicks.iter().map(|(lon, lat, down, _)| json!([lon, lat, down])).collect();
    let js = dir.0.join("page.js");
    std::fs::write(&js, format!("{BROWSER}{script}{CLICK}console.log(JSON.stringify({}.map(click)))", json!(at))).unwrap();
    let ran = std::process::Command::new("node").arg(&js).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let found: Vec<String> = serde_json::from_slice(&ran.stdout).unwrap();
    let wrong: Vec<_> = clicks.iter().zip(&found).filter(|(click, found)| click.3 != found.as_str()).collect();
    assert!(found.len() == clicks.len() && wrong.is_empty(), "click, and what it found: {wrong:?}");
}

fn places(name: &str, note: &str) -> Dataset {
    let fields = ["name", "note"].map(|f| Field::new(f, FieldType::Text)).to_vec();
    let mut ds = Dataset::new(name, GeometryType::Point, fields);
    ds.push(Some(Geometry::Point(Coord::new(0.0, 0.0))), vec![Cell::Text(format!("{name} one")), Cell::Text(note.into())]);
    ds
}

/// The attributes of the first feature of each layer in a page, by layer name.
fn attributes(page: &str) -> Value {
    let layers = page.split("const L=").nth(1).unwrap();
    let layers = Value::deserialize(&mut serde_json::Deserializer::from_str(layers)).unwrap();
    layers.as_array().unwrap().iter().map(|l| (l["name"].as_str().unwrap().to_string(), l["features"][0]["properties"].clone())).collect()
}

fn shared(path: &std::path::Path) -> Value {
    attributes(&std::fs::read_to_string(path).unwrap())
}

/// The same of each file of a web layer that has its features: the collection's items, the GeoJSON
/// and the page.
fn in_web_layer(path: &std::path::Path) -> Vec<Value> {
    let files = rustgis_data::zip::read(&std::fs::read(path).unwrap()).unwrap();
    let of = |(name, bytes): &(String, Vec<u8>)| {
        let text = std::str::from_utf8(bytes).unwrap();
        if name.ends_with(".html") {
            return Some(attributes(text)["Sites"].clone());
        }
        Some(serde_json::from_str::<Value>(text).ok()?.get("features")?[0]["properties"].clone())
    };
    files.iter().filter_map(of).collect()
}

#[test]
fn a_shared_web_map_holds_only_the_fields_chosen() {
    let mut s = new_session(Project::default());
    let sites = s.map_mut().add_dataset(places("Sites", "private"));
    s.map_mut().add_dataset(places("Wells", "public"));
    let dir = Dir::new("web-map-fields");
    let out = dir.0.join("map.html");
    let wells = json!({"name": "Wells one", "note": "public"});

    s.run("share.webMap", &json!({"path": &out})).unwrap();
    assert_eq!(shared(&out), json!({"Sites": {"name": "Sites one", "note": "private"}, "Wells": wells}), "every field by default");

    // The name in another case, as other commands take it; the layer not given keeps every field.
    s.run("share.webMap", &json!({"path": &out, "fields": [{"layer": "Sites", "fields": ["NAME"]}]})).unwrap();
    let kept = json!({"Sites": {"name": "Sites one"}, "Wells": wells});
    assert_eq!(shared(&out), kept);
    assert_eq!(s.run("share.jobs", &json!({})).unwrap()["items"][0]["fields"], json!([{"layer": sites, "fields": ["name"]}]));

    // Save Web Map leaves it out again, also after an Undo that gives the item back as it was first
    // shared: the file still has what it was last given.
    s.run("share.saveWebMap", &json!({})).unwrap();
    assert_eq!(shared(&out), kept);
    for _ in 0..2 {
        s.run("edit.undo", &json!({})).unwrap();
    }
    assert_eq!(s.project.shared.len(), 1);
    s.run("share.saveWebMap", &json!({})).unwrap();
    assert_eq!(shared(&out), kept);

    s.run("share.webMap", &json!({"path": &out, "fields": [{"layer": sites, "fields": []}]})).unwrap();
    assert_eq!(shared(&out), json!({"Sites": {}, "Wells": wells}));
}

#[test]
fn updating_a_share_never_adds_fields_nobody_chose() {
    let fields = json!([{"layer": "Sites", "fields": ["name"]}]);
    for (share, save, given, file) in [
        ("share.webMap", "share.saveWebMap", fields, "map.html"),
        ("share.webLayer", "share.replaceWebLayer", json!(["name"]), "layer.zip"),
    ] {
        let mut s = new_session(Project::default());
        let mut sites = places("Sites", "private");
        sites.fields.push(Field::new("Name", FieldType::Text));
        sites.features.push_column(vec![Cell::Text("private".into())]).unwrap();
        s.map_mut().add_dataset(sites);
        let dir = Dir::new("share-fields-later");
        let out = dir.0.join(file);
        s.run(share, &json!({"layer": "Sites", "path": &out, "fields": given})).unwrap();
        let before = std::fs::read(&out).unwrap();
        let refused = |s: &mut Session, p: Value| {
            let refused = s.run(save, &p).unwrap_err();
            assert!(refused.contains("fields were left out when this was shared"), "{refused}");
            assert_eq!(std::fs::read(&out).unwrap(), before, "the file shared stays");
        };

        // Another layer: on the map, or given in place of the first.
        let later = s.map_mut().add_dataset(places("Later", "private"));
        refused(&mut s, json!({"layer": "Later"}));
        s.map_mut().layer_mut(later).unwrap().visible = false;
        s.run(save, &json!({})).unwrap();

        // Its field gone, the one named alike but for case isn't taken for it.
        s.run("edit.deleteField", &json!({"layer": "Sites", "field": "name"})).unwrap();
        refused(&mut s, json!({}));
        let given = if share == "share.webMap" { json!([]) } else { json!(["note"]) };
        s.run(save, &json!({"fields": given})).unwrap();
        if share == "share.webMap" {
            assert_eq!(shared(&out), json!({"Sites": {"note": "private", "Name": "private"}}));
        } else {
            assert_eq!(in_web_layer(&out), vec![json!({"note": "private"}); 3]);
        }
    }
}

#[test]
fn a_layer_hidden_for_one_save_keeps_its_choice() {
    let mut s = new_session(Project::default());
    let sites = s.map_mut().add_dataset(places("Sites", "private"));
    s.map_mut().add_dataset(places("Wells", "public"));
    let dir = Dir::new("web-map-fields-hidden");
    let out = dir.0.join("map.html");
    s.run("share.webMap", &json!({"path": &out, "fields": [{"layer": "Sites", "fields": ["name"]}]})).unwrap();
    for visible in [false, true] {
        s.map_mut().layer_mut(sites).unwrap().visible = visible;
        s.run("share.saveWebMap", &json!({})).unwrap();
        assert_eq!(shared(&out)["Sites"], if visible { json!({"name": "Sites one"}) } else { Value::Null });
    }
}

#[test]
fn fields_given_for_a_hidden_layer_hold_once_it_is_shown() {
    let mut s = new_session(Project::default());
    let sites = s.map_mut().add_dataset(places("Sites", "private"));
    s.map_mut().layer_mut(sites).unwrap().visible = false;
    let dir = Dir::new("web-map-fields-given-hidden");
    let out = dir.0.join("map.html");
    s.run("share.webMap", &json!({"path": &out, "fields": [{"layer": "Sites", "fields": ["name"]}]})).unwrap();
    assert_eq!(shared(&out), json!({}));
    s.map_mut().layer_mut(sites).unwrap().visible = true;
    s.run("share.saveWebMap", &json!({})).unwrap();
    assert_eq!(shared(&out), json!({"Sites": {"name": "Sites one"}}));
}

#[test]
fn a_web_layers_feature_ids_dont_give_away_a_key_left_out() {
    let mut s = new_session(Project::default());
    let mut ds = places("Sites", "public");
    ds.fields.push(Field::new("key", FieldType::Integer));
    ds.features.push_column(vec![Cell::Int(987_654)]).unwrap();
    // As a database's reader numbers features by their key.
    ds.features.set_id(0, 987_654);
    s.map_mut().add_dataset(ds);
    let dir = Dir::new("web-layer-key");
    let out = dir.0.join("layer.zip");
    // Only a share without the key has its features numbered, and says so.
    for (fields, holding, numbered) in
        [(Value::Null, 3, false), (json!(["name", "key"]), 3, false), (json!(["key"]), 3, false), (json!(["name", "note"]), 0, true)]
    {
        let mark = s.notice_mark();
        s.run("share.webLayer", &json!({"layer": "Sites", "path": &out, "fields": fields})).unwrap();
        let said: Vec<_> = s.notices_since(mark).iter().filter(|n| n.loss() == Some(LossCode::ChangedFeatureIds)).collect();
        assert_eq!(said.len(), usize::from(numbered), "{said:?}");
        assert!(said.iter().all(|n| n.text.contains("1 feature(s)") && n.text.contains("could give away the fields it leaves out")));
        let files = rustgis_data::zip::read(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(files.iter().filter(|(_, b)| String::from_utf8_lossy(b).contains("987654")).count(), holding);
    }
}

#[test]
fn ids_that_arent_a_fields_values_now_are_not_shared_without_it() {
    // A negative key, and one edited in all but a row, each with its features' ids.
    for (keys, ids) in [(vec![-5], vec![(-5i64).cast_unsigned()]), (vec![987_654, 333_333], vec![987_654, 222_222])] {
        let mut s = new_session(Project::default());
        let mut ds = Dataset::new("Sites", GeometryType::Point, ["key", "note"].map(|f| Field::new(f, FieldType::Integer)).to_vec());
        for (row, (key, id)) in keys.iter().zip(&ids).enumerate() {
            ds.push(Some(Geometry::Point(Coord::new(row as f64, 0.0))), vec![Cell::Int(*key), Cell::Int(7)]);
            ds.features.set_id(row, *id);
        }
        s.map_mut().add_dataset(ds);
        let dir = Dir::new("web-layer-key-edited");
        let out = dir.0.join("layer.zip");
        let mark = s.notice_mark();
        s.run("share.webLayer", &json!({"layer": "Sites", "path": &out, "fields": ["note"]})).unwrap();
        assert!(s.notices_since(mark).iter().any(|n| n.loss() == Some(LossCode::ChangedFeatureIds)));
        for (name, bytes) in rustgis_data::zip::read(&std::fs::read(&out).unwrap()).unwrap() {
            let text = String::from_utf8_lossy(&bytes);
            assert!(ids.iter().all(|id| !text.contains(&id.to_string())), "{name}");
        }
    }
}

#[test]
fn a_dialog_never_ticks_a_field_left_out_that_takes_anothers_name() {
    use rustgis_engine::cmd::sharing::fields::to_choose;
    let mut ds = places("Sites", "private");
    ds.fields[0].name = "note".into();
    let mut s = new_session(Project::default());
    let id = s.map_mut().add_dataset(ds);
    let dir = Dir::new("share-fields-survivor");
    s.run("share.webLayer", &json!({"layer": "Sites", "path": dir.0.join("layer.zip"), "fields": ["note"]})).unwrap();
    let ticks = |s: &Session| to_choose(s, Some(id)).unwrap().layers[0].fields.iter().map(|f| f.on).collect::<Vec<_>>();
    assert_eq!(ticks(&s), [true, false]);
    // The one left out is written as `note` now.
    let l = s.map_mut().layer_mut(id).unwrap();
    l.dataset.fields.remove(0);
    l.dataset.features.remove_column(0);
    assert_eq!(ticks(&s), [false]);
}

/// On a disk that ignores case, as a Mac's or Windows', both names are one file.
#[test]
fn a_path_in_another_case_is_the_same_file_where_the_disk_says_so() {
    let mut s = new_session(Project::default());
    s.map_mut().add_dataset(places("Sites", "private"));
    let dir = Dir::new("web-map-fields-case");
    let (upper, lower) = (dir.0.join("Map.html"), dir.0.join("map.html"));
    s.run("share.webMap", &json!({"path": &upper})).unwrap();
    let one_file = lower.exists();
    s.run("share.webMap", &json!({"path": &lower, "fields": [{"layer": "Sites", "fields": ["name"]}]})).unwrap();
    let first = s.project.shared[0].id;
    s.run("share.saveWebMap", &json!({"item": first})).unwrap();
    assert_eq!(shared(&upper)["Sites"].get("note").is_none(), one_file);
}

#[test]
fn a_shared_file_gone_since_is_asked_about_when_fields_were_left_out() {
    let sites = json!([{"layer": "Sites", "fields": ["name"]}]);
    for (share, save, given, file) in
        [("share.webMap", "share.saveWebMap", sites, "Map.html"), ("share.webLayer", "share.replaceWebLayer", json!(["name"]), "Layer.zip")]
    {
        let mut s = new_session(Project::default());
        s.map_mut().add_dataset(places("Sites", "private"));
        let dir = Dir::new("Share-Fields-Gone");
        let out = dir.0.join(file);
        // Nothing left out: written anew, as ever.
        s.run(share, &json!({"layer": "Sites", "path": &out})).unwrap();
        std::fs::remove_file(&out).unwrap();
        s.run(save, &json!({})).unwrap();

        s.run(share, &json!({"layer": "Sites", "path": &out, "fields": given})).unwrap();
        std::fs::remove_file(&out).unwrap();
        let refused = s.run(save, &json!({})).unwrap_err();
        assert!(refused.contains("isn't there as this session shared it") && !out.exists(), "{refused}");
        s.run(save, &json!({"fields": given})).unwrap();
        s.run(save, &json!({})).unwrap();
        let has = if file == "Map.html" { shared(&out)["Sites"].clone() } else { in_web_layer(&out)[0].clone() };
        assert_eq!(has, json!({"name": "Sites one"}));
    }
}

#[test]
fn fields_left_out_of_a_map_dont_stop_the_kinds_that_have_none_to_choose() {
    let mut s = new_session(Project::default());
    s.map_mut().add_dataset(places("Sites", "private"));
    let ring = [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.0, 0.0)].map(|(x, y)| Coord::new(x, y)).to_vec();
    let mut lots = Dataset::new("Lots", GeometryType::Polygon, Vec::new());
    lots.push(Some(Geometry::Polygon(vec![vec![ring]])), Vec::new());
    s.map_mut().add_dataset(lots);
    let dir = Dir::new("share-fields-scene");
    s.run("share.webScene", &json!({"path": dir.0.join("scene.gltf")})).unwrap();
    s.run("share.webMap", &json!({"path": dir.0.join("map.html"), "fields": [{"layer": "Sites", "fields": []}]})).unwrap();
    s.run("share.saveWebScene", &json!({})).unwrap();
}

#[test]
fn a_web_layers_file_answers_only_for_the_layer_it_has() {
    let mut s = new_session(Project::default());
    for name in ["Sites", "Wells", "Roads"] {
        s.map_mut().add_dataset(places(name, "private"));
    }
    let dir = Dir::new("share-fields-other-layer");
    let out = dir.0.join("layer.zip");
    s.run("share.webLayer", &json!({"layer": "Sites", "path": &out, "fields": ["name"]})).unwrap();
    s.run("share.webLayer", &json!({"layer": "Wells", "path": &out})).unwrap();
    s.run("share.replaceWebLayer", &json!({"layer": "Roads"})).unwrap();
}

#[test]
fn a_dialog_starts_from_a_layers_last_choice_not_a_map_saved_since_without_it() {
    use rustgis_engine::cmd::sharing::fields::to_choose;
    let mut s = new_session(Project::default());
    let id = s.map_mut().add_dataset(places("Sites", "private"));
    s.map_mut().add_dataset(places("Wells", "public"));
    let dir = Dir::new("share-fields-last-choice");
    s.run("share.webMap", &json!({"path": dir.0.join("map.html")})).unwrap();
    s.run("share.webLayer", &json!({"layer": "Sites", "path": dir.0.join("layer.zip"), "fields": ["name"]})).unwrap();
    s.map_mut().layer_mut(id).unwrap().visible = false;
    s.run("share.saveWebMap", &json!({})).unwrap();
    let ticks: Vec<bool> = to_choose(&s, Some(id)).unwrap().layers[0].fields.iter().map(|f| f.on).collect();
    assert_eq!(ticks, [true, false]);
}

#[cfg(unix)]
#[test]
fn a_share_through_a_linked_folder_is_the_same_file() {
    let mut s = new_session(Project::default());
    s.map_mut().add_dataset(places("Sites", "private"));
    let dir = Dir::new("web-map-fields-link");
    std::fs::create_dir(dir.0.join("real")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("real"), dir.0.join("link")).unwrap();
    let out = |folder: &str| dir.0.join(folder).join("map.html");
    s.run("share.webMap", &json!({"path": out("real")})).unwrap();
    s.run("share.webMap", &json!({"path": out("link"), "fields": [{"layer": "Sites", "fields": ["name"]}]})).unwrap();
    let first = s.project.shared[0].id;
    s.run("share.saveWebMap", &json!({"item": first})).unwrap();
    assert_eq!(shared(&out("real")), json!({"Sites": {"name": "Sites one"}}));
}

#[test]
fn another_kind_of_share_at_the_same_path_lists_no_fields() {
    let mut s = new_session(Project::default());
    s.map_mut().add_dataset(places("Sites", "private"));
    let dir = Dir::new("share-fields-other-kind");
    let out = dir.0.join("sites.zip");
    let listed = |s: &mut Session| s.run("share.jobs", &json!({})).unwrap()["items"][0].get("fields").cloned();
    s.run("share.webLayer", &json!({"layer": "Sites", "path": &out, "fields": ["name"]})).unwrap();
    assert_eq!(listed(&mut s), Some(json!(["name"])));
    let item = s.project.shared[0].id;
    s.run("share.removeItem", &json!({"item": item})).unwrap();
    s.run("share.geodataService", &json!({"path": &out})).unwrap();
    assert_eq!(listed(&mut s), None);
}

#[test]
fn a_field_that_takes_the_name_of_one_left_out_is_asked_about() {
    let mut s = new_session(Project::default());
    let mut ds = places("Sites", "private");
    ds.fields[0].name = "note".into();
    let id = s.map_mut().add_dataset(ds);
    let dir = Dir::new("share-fields-renumbered");
    let out = dir.0.join("map.html");
    s.run("share.webMap", &json!({"path": &out, "fields": [{"layer": "Sites", "fields": ["note"]}]})).unwrap();
    // The first `note` goes, the second is written as `note` now, and another as `note_1`.
    let l = s.map_mut().layer_mut(id).unwrap();
    l.dataset.fields.remove(0);
    l.dataset.features.remove_column(0);
    l.dataset.fields.push(Field::new("note_1", FieldType::Text));
    l.dataset.features.push_column(vec![Cell::Null]).unwrap();
    assert!(s.run("share.saveWebMap", &json!({})).unwrap_err().contains("fields were left out when this was shared"));
}

#[test]
fn a_shared_web_layer_has_the_chosen_fields_in_none_of_its_files_but_its_colours() {
    let mut s = new_session(Project::default());
    let id = s.map_mut().add_dataset(places("Sites", "private"));
    let l = s.map_mut().layer_mut(id).unwrap();
    l.labels.enabled = true;
    l.labels.default.field = "note".into();
    s.run("layer.symbology", &json!({"layer": "Sites", "type": "unique", "field": "note"})).unwrap();
    let dir = Dir::new("web-layer-fields");
    let out = dir.0.join("layer.zip");
    let files = || rustgis_data::zip::read(&std::fs::read(&out).unwrap()).unwrap();
    let style_notes = |s: &Session| {
        s.notices_since(0)
            .iter()
            .filter(|n| n.text.contains("style is without"))
            .map(|n| (n.loss(), n.text.to_string()))
            .collect::<Vec<_>>()
    };

    s.run("share.webLayer", &json!({"layer": "Sites", "path": &out})).unwrap();
    let with = files();
    let holding = |files: &[(String, Vec<u8>)]| {
        files.iter().filter(|(_, b)| ["private", "\"note\""].iter().any(|t| String::from_utf8_lossy(b).contains(t))).count()
    };
    assert_eq!(holding(&with), 4, "the collection, the GeoJSON, the style and the page");
    assert!(style_notes(&s).is_empty());

    s.run("share.webLayer", &json!({"layer": "Sites", "path": &out, "fields": ["name"]})).unwrap();
    let without = files();
    assert_eq!(holding(&without), 0);
    assert_eq!(without.len(), with.len());
    let named = without.iter().filter(|(_, b)| String::from_utf8_lossy(b).contains("Sites one")).count();
    assert_eq!(named, 3, "the field kept");
    let notes = style_notes(&s);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].0, Some(LossCode::ApproximatedStyle));
    assert!(s.notices_since(0).iter().any(|n| n.text.contains("still set its symbols") && n.text.contains("Sites (note)")));
    let l = s.map().layer(id).unwrap();
    assert!(l.dataset.fields.len() == 2 && l.labels.enabled && l.renderer.field() == Some("note"), "the layer itself is as it was");
}

#[test]
fn widths_by_an_expression_on_a_field_left_out_are_named() {
    let mut s = new_session(Project::default());
    let mut ds = Dataset::new("Roads", GeometryType::Polyline, ["lanes", "width"].map(|f| Field::new(f, FieldType::Double)).to_vec());
    for (i, y) in [0.0, 1.0].into_iter().enumerate() {
        let line = Geometry::Line(vec![vec![Coord::new(0.0, y), Coord::new(1.0, y)]]);
        ds.push(Some(line), vec![Cell::Float(i as f64 + 1.0), Cell::Float(i as f64 + 2.0)]);
    }
    let id = s.map_mut().add_dataset(ds);
    s.run("layer.symbolBy", &json!({"layer": "Roads", "strokeWidth": "width"})).unwrap();
    s.run("layer.sizeBy", &json!({"layer": "Roads", "field": "lanes"})).unwrap();
    assert!(s.map().layer(id).unwrap().size_by.is_some());
    let dir = Dir::new("web-layer-widths");
    let out = dir.0.join("layer.zip");
    for (fields, lost) in [(json!(["lanes", "width"]), false), (json!(["lanes"]), true)] {
        let mark = s.notice_mark();
        s.run("share.webLayer", &json!({"layer": "Roads", "path": &out, "fields": fields})).unwrap();
        let said: Vec<_> = s.notices_since(mark).iter().filter(|n| n.loss() == Some(LossCode::ApproximatedStyle)).collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].text.contains("without its widths by expression"), lost, "{said:?}");
    }
}

#[test]
fn fields_named_alike_are_chosen_one_by_one() {
    let mut ds = places("Sites", "private");
    ds.fields[0].name = "note".into();
    let mut s = new_session(Project::default());
    s.map_mut().add_dataset(ds);
    let dir = Dir::new("share-fields-alike");
    let (page, zip) = (dir.0.join("map.html"), dir.0.join("layer.zip"));
    for (field, value, other) in [("note", "Sites one", "private"), ("note_1", "private", "Sites one")] {
        s.run("share.webMap", &json!({"path": &page, "fields": [{"layer": "Sites", "fields": [field]}]})).unwrap();
        assert_eq!(shared(&page), json!({"Sites": {field: value}}));
        s.run("share.webLayer", &json!({"path": &zip, "layer": "Sites", "fields": [field]})).unwrap();
        let files = rustgis_data::zip::read(&std::fs::read(&zip).unwrap()).unwrap();
        for (name, bytes) in &files {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains(other), "{name}");
        }
        assert_eq!(in_web_layer(&zip), vec![json!({field: value}); 3]);
    }
}

#[test]
fn fields_a_share_cant_take_are_refused_before_its_file() {
    let mut s = new_session(Project::default());
    let mut ds = places("Sites", "private");
    ds.fields.extend(["Id", "ID"].map(|f| Field::new(f, FieldType::Text)));
    for f in ["a", "b"] {
        ds.features.push_column(vec![Cell::Text(f.into())]).unwrap();
    }
    s.map_mut().add_dataset(ds);
    let dir = Dir::new("share-fields-refused");
    let out = dir.0.join("map.html");
    let of_sites = |fields: Value| json!([{"layer": "Sites", "fields": fields}]);
    let refusals = [
        (json!("name"), "fields is a list"),
        (json!([{"fields": ["name"]}]), "fields is a list"),
        (json!([{"layer": "Roads", "fields": ["name"]}]), "no layer named 'Roads'"),
        (json!([{"layer": "Sites"}]), "the \"fields\" of 'Sites'"),
        (of_sites(json!([1])), "the \"fields\" of 'Sites'"),
        (of_sites(json!(["nmae"])), "Sites has no field 'nmae'"),
        (of_sites(json!(["id"])), "ambiguous"),
        (json!([{"layer": "Sites", "fields": []}, {"layer": "Sites", "fields": ["note"]}]), "twice"),
    ];
    for (fields, why) in refusals {
        let refused = s.run("share.webMap", &json!({"path": &out, "fields": fields})).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    for (fields, why) in [(json!("name"), "the \"fields\" of 'Sites'"), (json!(["nmae"]), "Sites has no field 'nmae'")] {
        let refused = s.run("share.webLayer", &json!({"layer": "Sites", "path": &out, "fields": fields})).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    assert!(!out.exists());
}
