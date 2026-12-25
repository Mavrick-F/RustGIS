use super::*;
use rustgis_data::loss::LossCode;
use serde_json::json;

/// A small layer file: a layer of a GeoJSON-less folder's shapefile `name`, below a group.
fn layer_file(name: &str) -> String {
    json!({"type": "CIMLayerDocument", "version": "3.3.0", "layers": ["CIMPATH=map/g.json"], "layerDefinitions": [
        {"type": "CIMGroupLayer", "name": "Base", "uRI": "CIMPATH=map/g.json", "visibility": true, "layers": ["CIMPATH=map/a.json"]},
        {"type": "CIMFeatureLayer", "name": "Towns", "uRI": "CIMPATH=map/a.json", "visibility": true, "transparency": 25,
            "minScale": 100_000,
            "featureTable": {"type": "CIMFeatureTable", "definitionExpression": "pop > 5", "dataConnection": {
                "type": "CIMStandardDataConnection", "workspaceFactory": "Shapefile", "workspaceConnectionString": "DATABASE=.", "dataset": name}},
            "renderer": {"type": "CIMSimpleRenderer", "symbol": {"type": "CIMSymbolReference", "symbol": {"type": "CIMPointSymbol"}}}}]})
    .to_string()
}

#[test]
fn a_layer_whose_data_is_missing_is_kept_with_its_style() {
    let mut s = Session::sample();
    let maps = s.project.maps.len();
    let out = s.run("project.importArcgis", &json!({"text": layer_file("gone"), "dir": "/nowhere"})).unwrap();
    assert_eq!(s.project.maps.len(), maps + 1);
    assert_eq!(out["layers"], json!(["Towns"]));
    let m = s.map();
    let l = m.layers.first().unwrap();
    assert_eq!((l.name.as_str(), l.transparency, l.definition_query.as_deref()), ("Towns", 25.0, Some("pop > 5")));
    assert_eq!(l.geometry_type(), rustgis_data::GeometryType::Point);
    assert_eq!(l.min_scale, Some(100_000.0 * cim::ARCGIS_SCALE));
    assert_eq!(l.linked_file(), Some("/nowhere/gone.shp"));
    assert!(l.source.as_ref().is_some_and(|s| s.error.is_some()));
    assert_eq!(m.groups.iter().map(|g| (g.name.as_str(), g.children.clone())).collect::<Vec<_>>(), [("Base", vec![l.id])]);
    let notes = out["notes"].as_array().unwrap();
    assert!(notes.iter().any(|n| n["loss"] == LossCode::DroppedUnreadableLayer.spec().id), "{notes:?}");
    // The other importer's name is nowhere in what is said.
    assert!(!out.to_string().contains("QGIS"), "{out}");
    assert!(s.notices.iter().all(|n| !n.text.to_string().contains("QGIS")));
    s.run("edit.undo", &json!({})).unwrap();
    assert_eq!(s.project.maps.len(), maps);
}

#[test]
fn a_file_that_is_no_arcgis_file_is_refused() {
    let mut s = Session::sample();
    let maps = s.project.maps.len();
    for text in ["", "{}", "<qgis/>", "{\"type\": \"CIMChart\"}"] {
        assert!(s.run("project.importArcgis", &json!({"text": text})).is_err(), "{text}");
    }
    assert!(s.run("project.importArcgis", &json!({"text": layer_file("a"), "map": "Other"})).is_err());
    assert!(s.run("project.importArcgis", &json!({})).is_err());
    assert_eq!(s.project.maps.len(), maps);
}

#[test]
fn a_file_given_as_data_is_named_by_its_name() {
    use base64::Engine;
    let mut s = Session::sample();
    let doc = json!({"type": "CIMMapDocument", "mapDefinition": {"type": "CIMMap", "layers": []}}).to_string();
    let data = base64::engine::general_purpose::STANDARD.encode(doc);
    let out = s.run("project.importArcgis", &json!({"data": data, "name": "Town plan.mapx"})).unwrap();
    assert_eq!(out["map"], "Town plan");
}
