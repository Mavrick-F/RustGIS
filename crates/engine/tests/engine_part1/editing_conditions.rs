use crate::common::raster_fixture::dem_b64;
use crate::common::session_fixtures::similar_lifecycle_session;
use crate::common::{new_session, world};
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// Full Extent over shown layers that draw nothing says why it shows the world; over the sample's
/// layers it says nothing.
#[test]
fn full_extent_says_when_the_shown_layers_have_nothing_to_zoom_to() {
    let said = |s: &mut Session| {
        let mark = s.notice_mark();
        s.run("map.zoomFull", &json!({})).unwrap();
        s.notices_since(mark).iter().filter(|n| n.text.contains("nothing to zoom to")).count()
    };
    let mut s = world();
    assert_eq!(said(&mut s), 0);
    let ids: Vec<u32> = s.map().layers.iter().map(|l| l.id).collect();
    let cities = s.map().layer_by_name("Cities").unwrap().id;
    for l in ids.into_iter().filter(|l| *l != cities) {
        s.run("layer.visibility", &json!({"layer": l, "visible": false})).unwrap();
    }
    s.run("layer.definitionQuery", &json!({"layer": cities, "where": "1 = 0"})).unwrap();
    assert_eq!(said(&mut s), 1);
}

#[test]
fn degenerate_geometry_and_deleted_fields() {
    let mut s = world();
    for g in [
        json!({"type": "LineString", "coordinates": [[0, 0]]}),
        json!({"type": "MultiPoint", "coordinates": []}),
        json!({"type": "MultiPolygon", "coordinates": []}),
    ] {
        let layer = if g["type"] == "LineString" {
            "Rivers"
        } else if g["type"] == "MultiPoint" {
            "Cities"
        } else {
            "Countries"
        };
        assert!(s.run("edit.addFeature", &json!({"layer": layer, "geometry": g})).is_err(), "{g}");
    }
    // A field the definition query or a display filter reads isn't deleted: without it, they
    // would stop reading and the layer would show the rows they leave out.
    s.run("layer.definitionQuery", &json!({"layer": "Countries", "where": "pop_est > 1000"})).unwrap();
    let e = s.run("edit.deleteField", &json!({"layer": "Countries", "field": "pop_est"})).unwrap_err();
    assert!(e.contains("definition query (pop_est > 1000) uses 'pop_est'"), "{e}");
    assert_eq!(s.map().layer_by_name("Countries").unwrap().definition_query.as_deref(), Some("pop_est > 1000"));
    // A field the query doesn't read is deleted, and the query keeps the same rows.
    let shown = |s: &Session| s.map().layer_by_name("Countries").unwrap().visible_rows().iter().filter(|v| **v).count();
    let rows = shown(&s);
    s.run("edit.addField", &json!({"layer": "Countries", "name": "spare", "type": "text"})).unwrap();
    s.run("edit.deleteField", &json!({"layer": "Countries", "field": "spare"})).unwrap();
    assert_eq!(shown(&s), rows);
    s.run("layer.definitionQuery", &json!({"layer": "Countries", "where": ""})).unwrap();
    // A query that already didn't read (as an imported project can hold) is kept, text and all,
    // when another field is deleted.
    let broken = Some("no_such_field > 1".to_string());
    s.map_mut().layers.iter_mut().filter(|l| l.name == "Countries").for_each(|l| l.definition_query = broken.clone());
    s.run("edit.addField", &json!({"layer": "Countries", "name": "spare2", "type": "text"})).unwrap();
    s.run("edit.deleteField", &json!({"layer": "Countries", "field": "spare2"})).unwrap();
    assert_eq!(s.map().layer_by_name("Countries").unwrap().definition_query, broken);
    s.map_mut().layers.iter_mut().filter(|l| l.name == "Countries").for_each(|l| l.definition_query = None);
    let filters = json!({"layer": "Countries", "filters": [{"name": "Big", "where": "pop_est > 1000"}]});
    s.run("layer.displayFilters", &filters).unwrap();
    let e = s.run("edit.deleteField", &json!({"layer": "Countries", "field": "pop_est"})).unwrap_err();
    assert!(e.contains("display filter 'Big' uses 'pop_est'"), "{e}");
    // A field the display filter doesn't read is deleted, and the filter is kept as it was.
    s.run("edit.addField", &json!({"layer": "Countries", "name": "spare3", "type": "text"})).unwrap();
    s.run("edit.deleteField", &json!({"layer": "Countries", "field": "spare3"})).unwrap();
    let kept = &s.map().layer_by_name("Countries").unwrap().display_filters;
    assert!(kept.len() == 1 && kept[0].where_ == "pop_est > 1000");
    let l = s.map().layer_by_name("Countries").unwrap();
    assert!(l.dataset.field_index("pop_est").is_some() && l.display_filters.len() == 1);
    s.run("layer.displayFilters", &json!({"layer": "Countries", "filters": []})).unwrap();
    // Two fields named the same but for case: the query `pop > 1` reads the first, which deleting
    // `Pop` removes; it would otherwise go on to read the second without a word.
    s.run("layer.addDataText", &json!({"fileName": "twins.csv", "text": "lon,lat,Pop,pop\n1,2,5,0\n3,4,0,5\n"})).unwrap();
    s.run("layer.definitionQuery", &json!({"layer": "twins", "where": "pop > 1"})).unwrap();
    let e = s.run("edit.deleteField", &json!({"layer": "twins", "field": "Pop"})).unwrap_err();
    assert!(e.contains("definition query (pop > 1) uses 'Pop'"), "{e}");
    // The same with a field named like a keyword: `null` reads the field `Null` while it exists,
    // and would read the other one once deleting `Null` removes it.
    s.run("layer.addDataText", &json!({"fileName": "keywords.csv", "text": "lon,lat,Null,null\n1,2,5,0\n3,4,0,5\n"})).unwrap();
    s.run("layer.definitionQuery", &json!({"layer": "keywords", "where": "null = 5"})).unwrap();
    let e = s.run("edit.deleteField", &json!({"layer": "keywords", "field": "Null"})).unwrap_err();
    assert!(e.contains("definition query (null = 5) uses 'Null'"), "{e}");
    s.run("edit.deleteField", &json!({"layer": "Countries", "field": "pop_est"})).unwrap();
    let l = s.map().layer_by_name("Countries").unwrap();
    assert_eq!(l.renderer.kind_label(), "Single Symbol");
    s.run("edit.deleteField", &json!({"layer": "Countries", "field": "name"})).unwrap();
    assert!(!s.map().layer_by_name("Countries").unwrap().labels.enabled);
}

/// A polygon of more points than pixel editing takes is refused, not cut to its first ones (#2008).
#[test]
fn pixel_editing_refuses_a_polygon_it_would_cut() {
    let mut s = world();
    s.run("layer.addDataBytes", &json!({"fileName": "dem.tif", "data": dem_b64()})).unwrap();
    let dem = s.map().layers.iter().find(|l| l.is_raster()).unwrap().name.clone();
    let ring = vec![json!([10.01, 45.01]); 10_001];
    let error = s.run("raster.editPixels", &json!({"layer": dem, "polygon": ring, "value": 1})).unwrap_err();
    assert!(error.contains("10001 points"), "{error}");
}

/// Invalid explicit references must not fall back to the selected feature or replace selection.
#[test]
fn similar_rejects_invalid_rows_without_selecting() {
    let (mut s, id) = similar_lifecycle_session(new_session(Project::default()));
    s.run("select.rows", &json!({"layer":id,"rows":[0]})).unwrap();
    let depth = s.undo_depth();
    for row in [json!(-1), json!("1"), json!(1.5), json!(u64::MAX)] {
        let error = s.run("data.similar", &json!({"layer":id,"row":row,"fields":["n"]})).unwrap_err();
        assert!(error.contains("row"), "{row}: {error}");
        assert_eq!(s.map().layer(id).unwrap().selection, vec![0]);
        assert_eq!(s.undo_depth(), depth);
    }
    let params = json!({"layer":id,"fields":["n"],"select":false});
    let expected = s.run("data.similar", &params).unwrap();
    for row in [Value::Null, json!(0)] {
        let mut params = params.clone();
        params["row"] = row;
        assert_eq!(s.run("data.similar", &params).unwrap(), expected);
    }
    // An integral float, as some clients send, is the same row as the integer.
    let mut whole = params.clone();
    whole["row"] = json!(1);
    let expected = s.run("data.similar", &whole).unwrap();
    whole["row"] = json!(1.0);
    assert_eq!(s.run("data.similar", &whole).unwrap(), expected);
}

/// Invalid counts must be refused rather than silently changing the requested ranking size.
#[test]
fn similar_rejects_invalid_counts_without_selecting() {
    let (mut s, id) = similar_lifecycle_session(new_session(Project::default()));
    s.run("select.rows", &json!({"layer":id,"rows":[0]})).unwrap();
    let depth = s.undo_depth();
    for count in [json!(0), json!(0.0), json!(1001), json!(-1), json!("2"), json!(1.5)] {
        let error = s.run("data.similar", &json!({"layer":id,"row":0,"count":count,"fields":["n"]})).unwrap_err();
        assert!(error.contains("count"), "{count}: {error}");
        assert_eq!(s.map().layer(id).unwrap().selection, vec![0]);
        assert_eq!(s.undo_depth(), depth);
    }
    let params = json!({"layer":id,"row":0,"fields":["n"],"select":false});
    let expected = s.run("data.similar", &params).unwrap();
    let mut params = params;
    params["count"] = Value::Null;
    assert_eq!(s.run("data.similar", &params).unwrap(), expected);
    for count in [1, 1000] {
        params["count"] = json!(count);
        assert_eq!(s.run("data.similar", &params).unwrap()["similar"].as_array().unwrap().len(), count.min(2));
    }
    // An integral float, as some clients send, is the same count as the integer.
    params["count"] = json!(5);
    let five = s.run("data.similar", &params).unwrap();
    params["count"] = json!(5.0);
    assert_eq!(s.run("data.similar", &params).unwrap(), five);
}
