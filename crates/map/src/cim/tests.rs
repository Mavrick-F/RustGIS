use super::*;
use crate::effects::Blend;
use serde_json::json;

fn read(doc: &Value) -> (Vec<Project>, Report) {
    let mut report = Report::default();
    let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false));
    let projects = read_projects(doc.to_string().as_bytes(), "/data/project", &mut images, &mut report).unwrap();
    (projects, report)
}

fn roads(name: &str, uri: &str) -> Value {
    json!({"type": "CIMFeatureLayer", "name": name, "uRI": uri, "visibility": true, "blendingMode": "Alpha",
        "sourceModifiedTime": {"type": "TimeInstant"},
        "featureTable": {"type": "CIMFeatureTable", "definitionExpression": "[kind] = 1", "dataConnection": {
            "type": "CIMStandardDataConnection", "workspaceFactory": "FileGDB",
            "workspaceConnectionString": "DATABASE=..\\base.gdb", "dataset": name}},
        "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMLineSymbol"}}}})
}

fn map_document() -> Value {
    let mut b = roads("b", "CIMPATH=map/b.json");
    b["minScale"] = json!(50_000);
    b["blendingMode"] = json!("Multiply");
    json!({"type": "CIMMapDocument", "version": "3.3.0",
        "mapDefinition": {"type": "CIMMap", "name": "Town", "uRI": "CIMPATH=map/map.json", "defaultViewingMode": "Map",
            "spatialReference": {"wkid": 102_100, "latestWkid": 3857},
            "defaultExtent": {"xmin": 0, "ymin": 0, "xmax": 1000, "ymax": 500, "spatialReference": {"wkid": 102_100, "latestWkid": 3857}},
            "defaultRotation": 30, "layers": ["CIMPATH=map/a.json", "CIMPATH=map/g.json"],
            "bookmarks": [{"type": "CIMBookmark", "name": "Centre", "location": {"xmin": 1, "ymin": 1, "xmax": 2, "ymax": 2}}]},
        "layerDefinitions": [
            b,
            {"type": "CIMGroupLayer", "name": "Group", "uRI": "CIMPATH=map/g.json", "visibility": false, "expanded": true,
                "layers": ["CIMPATH=map/b.json", "CIMPATH=map/g.json"]},
            roads("a", "CIMPATH=map/a.json")]})
}

#[test]
fn a_maps_layers_and_groups_come_in_drawing_order() {
    let (projects, _) = read(&map_document());
    let [p] = projects.as_slice() else { panic!("{}", projects.len()) };
    assert_eq!((p.title.as_str(), p.crs.as_deref(), p.rotation), ("Town", Some("EPSG:3857"), 30.0));
    assert_eq!(p.extent, Some([0.0, 0.0, 1000.0, 500.0]));
    assert_eq!(p.bookmarks.iter().map(|b| (b.name.as_str(), b.extent)).collect::<Vec<_>>(), [("Centre", [1.0, 1.0, 2.0, 2.0])]);
    let [a, b] = p.layers.as_slice() else { panic!("{}", p.layers.len()) };
    assert_eq!((a.name.as_str(), a.visible, a.group), ("a", true, None));
    assert_eq!((b.name.as_str(), b.visible, b.checked, b.group), ("b", false, true, Some(0)));
    assert_eq!(p.groups.iter().map(|g| (g.name.as_str(), g.checked, g.expanded)).collect::<Vec<_>>(), [("Group", false, true)]);
    assert_eq!(a.definition_query.as_deref(), Some("\"kind\" = 1"));
    assert!(matches!(&a.source, Source::File { path, layer: Some(l), .. } if path == "/data/base.gdb" && l == "a"));
    assert_eq!(a.stand_in.as_ref().map(|s| s.geometry), Some(rustgis_data::GeometryType::Polyline));
    assert_eq!((b.style.blend, b.style.min_scale), (Some(Blend::Multiply), Some(Some(50_000.0 * ARCGIS_SCALE))));
}

#[test]
fn a_layer_file_is_a_map_of_its_layers_and_what_is_unread_is_coded() {
    let mut a = roads("a", "CIMPATH=x/a.json");
    a["charts"] = json!([{"type": "CIMChart", "name": "c"}]);
    let (projects, report) = read(&json!({"type": "CIMLayerDocument", "layerDefinitions": [a]}));
    assert_eq!(projects.first().map(|p| (p.title.as_str(), p.layers.len())), Some(("a", 1)));
    assert!(report.notes.iter().any(|n| n.loss == Some(LossCode::DroppedArcgisChart) && n.layer == "a"));
    assert!(report.notes.iter().all(|n| n.loss.is_some() && !n.text.contains("QGIS")), "{:?}", report.notes);
}

#[test]
fn hostile_documents_are_refused_or_read_in_part() {
    let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false));
    for text in ["", "{", "[]", "{}", "{\"type\": \"CIMChart\"}", "PK\u{3}\u{4}", "<a>", "{\"type\": \"CIMLayerDocument\"}"] {
        assert!(read_projects(text.as_bytes(), "", &mut images, &mut Report::default()).is_err(), "{text}");
    }
    let deep = "[".repeat(100_000);
    assert!(read_projects(format!("{{\"type\":\"CIMMap\",\"layers\":{deep}").as_bytes(), "", &mut images, &mut Report::default()).is_err());
    let (projects, report) =
        read(&json!({"type": "CIMMap", "layers": ["CIMPATH=gone.json", 3, null], "bookmarks": {}, "defaultExtent": 1}));
    assert!(projects.first().is_some_and(|p| p.layers.is_empty()));
    assert!(report.notes.iter().any(|n| n.loss == Some(LossCode::DroppedArcgisLayer)));
}

/// Every development file reads without a panic. Not a check of CI's: the files aren't ours to
/// keep. `RUSTGIS_ARCGIS_FILES=<folder> cargo test … -- --ignored corpus --nocapture`.
#[test]
#[ignore = "needs a folder of ArcGIS Pro files"]
fn corpus() {
    let Ok(root) = std::env::var("RUSTGIS_ARCGIS_FILES") else { return };
    let mut todo = vec![std::path::PathBuf::from(root)];
    let (mut read, mut layers) = (0, 0);
    let mut losses: std::collections::BTreeMap<(String, String), usize> = Default::default();
    let mut failed: std::collections::BTreeMap<String, usize> = Default::default();
    while let Some(at) = todo.pop() {
        if at.is_dir() {
            todo.extend(std::fs::read_dir(&at).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        let ext = at.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
        if !EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }
        let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("not read", false));
        let mut report = Report::default();
        let start = web_time::Instant::now();
        match read_projects(&std::fs::read(&at).unwrap(), "/x", &mut images, &mut report) {
            Ok(p) => {
                read += 1;
                layers += p.iter().map(|p| p.layers.len()).sum::<usize>();
                for n in &report.notes {
                    let code = n.loss.map(|c| c.spec().id.to_string()).unwrap_or_default();
                    *losses.entry((code, n.text.chars().take(90).collect())).or_default() += n.count;
                }
            }
            Err(e) => *failed.entry(format!("{ext}: {e}")).or_default() += 1,
        }
        if start.elapsed().as_secs() > 2 {
            println!("slow: {} {:?}", at.display(), start.elapsed());
        }
    }
    println!("{read} files read, {layers} layers; not read: {failed:#?}");
    let mut losses: Vec<_> = losses.into_iter().collect();
    losses.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for ((code, text), n) in losses.iter().take(150) {
        println!("{n:7} {code:32} {text}");
    }
}

#[test]
fn templates_come_with_their_values_and_datum_transformations_are_said_once() {
    let template = |name: &str, items: serde_json::Value| json!({"type": "CIMRowTemplate", "name": name, "defaultValues": {"type": "PropertySet", "propertySetItems": items}});
    let mut layer = roads("a", "CIMPATH=a.json");
    layer["featureTemplates"] = json!([
        template("Oak", json!(["KIND", "oak", "AGE", 5, "NOTE", null])),
        template("oak", json!(["KIND", "x"])),
        template("Any", json!([]))
    ]);
    let step = |wkid: u32, name: &str| json!({"type": "CIMDatumTransform", "forward": true, "geoTransformation": {"geoTransforms": [{"wkid": wkid, "name": name}]}});
    let map = |steps: serde_json::Value| json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "name": "m", "layers": ["CIMPATH=a.json"], "datumTransforms": steps}, "layerDefinitions": [layer.clone()]});
    let read = |v: Value| {
        let (projects, report) = read(&v);
        (projects.into_iter().next().unwrap(), report.notes.iter().map(|n| (n.text.clone(), n.count)).collect::<Vec<_>>())
    };
    let (project, notes) = read(map(json!([step(1188, "Nothing_1")])));
    let t = &project.layers[0].templates;
    assert_eq!(t.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Oak", "oak (2)"]);
    assert_eq!(t[0].defaults.len(), 2);
    assert_eq!(notes, []);
    let (_, notes) = read(map(json!([step(9, "Here_1"), step(9, "Here_1"), step(8, "There_2")])));
    assert_eq!(notes, [("the datum transformations its map chose (Here_1 and others): RustGIS's own are used".to_string(), 1)]);
}

#[test]
fn what_a_map_asks_of_all_its_labels_is_said() {
    let notes = |placement: Value| {
        let (_, report) = read(&json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "name": "m",
            "layers": ["CIMPATH=a.json"], "generalPlacementProperties": placement}, "layerDefinitions": [roads("a", "CIMPATH=a.json")]}));
        report.notes.iter().filter(|n| n.loss == Some(LossCode::DroppedArcgisLabel)).count()
    };
    let group = |name: &str| json!({"type": "CIMMaplexKeyNumberGroup", "name": name});
    let maplex = |more: Value| {
        let mut v =
            json!({"type": "CIMMaplexGeneralPlacementProperties", "placementQuality": "High", "keyNumberGroups": [group("Default")]});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    assert_eq!(notes(maplex(json!({"dictionaries": [{"type": "CIMMaplexDictionary", "name": "d"}]}))), 0);
    assert_eq!(notes(maplex(json!({"dictionaries": [{"type": "CIMMaplexDictionary", "maplexDictionary": [{"text": "Street"}]}]}))), 1);
    assert_eq!(notes(maplex(json!({"drawUnplacedLabels": true, "keyNumberGroups": [group("a"), group("b")]}))), 2);
}

#[test]
fn filters_to_choose_by_hand_are_said_when_those_by_scale_are_used() {
    let mut layer = roads("a", "CIMPATH=a.json");
    layer["displayFilters"] = json!([{"type": "CIMDisplayFilter", "name": "near", "whereClause": "A = 1"}]);
    let notes = |layer: &Value| {
        let (_, report) = read(&json!({"type": "CIMLayerDocument", "layers": ["CIMPATH=a.json"], "layerDefinitions": [layer]}));
        report.notes.iter().filter(|n| n.text.contains("display filters")).count()
    };
    assert_eq!(notes(&layer), 0);
    layer["displayFilterChoices"] = json!([{"type": "CIMDisplayFilter", "name": "mine", "whereClause": "A = 2"}]);
    assert_eq!(notes(&layer), 1);
}
