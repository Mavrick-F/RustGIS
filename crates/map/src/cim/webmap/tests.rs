use super::*;
use crate::qgis::{Project, Report};
use crate::symbology::Renderer;
use rustgis_data::GeometryType;

/// What `v` reads as, and what is said of it.
fn read(v: &Value) -> (Vec<Project>, Report) {
    let mut report = Report::default();
    let mut images = |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("whose image isn't read here", false));
    let made = crate::cim::read_projects(v.to_string().as_bytes(), "", &mut images, &mut report).unwrap();
    (made, report)
}

fn dot(red: u8) -> Value {
    json!({"type": "esriSMS", "style": "esriSMSCircle", "size": 9, "color": [red, 0, 0, 255],
        "outline": {"type": "esriSLS", "style": "esriSLSSolid", "color": [0, 0, 0, 255], "width": 0.75}})
}

fn web_map(layers: Value) -> Value {
    json!({"operationalLayers": layers, "version": "2.30", "authoringApp": "ArcGISMapViewer", "authoringAppVersion": "1",
        "spatialReference": {"wkid": 102100, "latestWkid": 3857},
        "baseMap": {"title": "Base", "baseMapLayers": [
            {"id": "a", "layerType": "VectorTileLayer", "title": "Ground", "opacity": 1, "visibility": true,
                "styleUrl": "https://e.org/arcgis/rest/services/g/VectorTileServer/resources/styles/root.json"},
            {"id": "b", "layerType": "ArcGISTiledMapServiceLayer", "title": "Names", "isReference": true, "url": "https://e.org/arcgis/rest/services/n/MapServer"}]},
        "initialState": {"viewpoint": {"targetGeometry": {"xmin": 0, "ymin": 0, "xmax": 1000, "ymax": 500, "spatialReference": {"wkid": 102100}}}}})
}

fn towns(more: Value) -> Value {
    let mut l = json!({"id": "t", "title": "Towns", "layerType": "ArcGISFeatureLayer", "url": "https://e.org/arcgis/rest/services/t/FeatureServer/3",
        "opacity": 0.75, "visibility": true,
        "layerDefinition": {"definitionExpression": "POP > 5", "minScale": 100_000, "drawingInfo": {"renderer": {"type": "simple", "symbol": dot(200)}}}});
    if let (Some(l), Some(more)) = (l.as_object_mut(), more.as_object()) {
        l.extend(more.clone());
    }
    l
}

#[test]
fn a_web_maps_layers_are_in_drawing_order_with_their_look() {
    let (maps, report) = read(&web_map(json!([
        {"id": "r", "title": "Roads", "layerType": "ArcGISFeatureLayer", "url": "https://e.org/arcgis/rest/services/r/FeatureServer/0"},
        towns(json!({}))])));
    let [m] = maps.as_slice() else { panic!() };
    // Reference layers over the map's own, which are listed bottom first.
    assert_eq!(m.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Names", "Towns", "Roads", "Ground"]);
    assert_eq!((m.crs.as_deref(), m.extent), (Some("EPSG:3857"), Some([0.0, 0.0, 1000.0, 500.0])));
    let l = &m.layers[1];
    assert_eq!((l.definition_query.as_deref(), l.style.transparency), (Some("POP > 5"), Some(25.0)));
    assert!(matches!(&l.source, Source::ArcGis { url, layer, features: true, .. } if url.ends_with("/t/FeatureServer") && layer == "3"));
    let Some(Renderer::Single(s)) = &l.style.renderer else { panic!() };
    assert_eq!((s.fill, s.size), (crate::Rgba::rgb(200, 0, 0), 12.0));
    // One without a look of its own keeps its service's.
    assert!(m.layers[2].style.renderer.is_none());
    assert!(matches!(&m.layers[3].source, Source::ArcGis { layer, .. } if layer == "style"));
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

#[test]
fn classes_and_values_come_with_their_symbols() {
    let unique = json!({"type": "uniqueValue", "field1": "KIND", "defaultSymbol": dot(9), "defaultLabel": "Other",
        "uniqueValueInfos": [{"value": "a", "label": "A", "symbol": dot(10)}, {"value": 2, "symbol": dot(20)}]});
    let breaks = json!({"type": "classBreaks", "field": "POP", "minValue": 0, "classBreakInfos": [
        {"classMaxValue": 10, "label": "few", "symbol": dot(30)}, {"classMaxValue": 20, "label": "many", "symbol": dot(40)}]});
    let of = |r: Value| {
        let (maps, report) = read(&web_map(json!([towns(json!({"layerDefinition": {"drawingInfo": {"renderer": r}}}))])));
        assert!(report.notes.is_empty(), "{:?}", report.notes);
        maps[0].layers[1].style.renderer.clone().unwrap()
    };
    let Renderer::Unique { field, classes, other_off, other_label, .. } = of(unique) else { panic!() };
    assert_eq!((field.as_str(), other_off, other_label.as_deref()), ("KIND", false, Some("Other")));
    assert_eq!(classes.iter().map(|(k, s)| (k.as_str(), s.fill.r())).collect::<Vec<_>>(), [("a", 10), ("2", 20)]);
    let Renderer::Graduated { field, breaks, symbols, min, .. } = of(breaks) else { panic!() };
    assert_eq!((field.as_str(), breaks, min), ("POP", vec![10.0, 20.0], 0.0));
    assert_eq!(symbols.iter().map(|s| s.fill.r()).collect::<Vec<_>>(), [30, 40]);
}

/// As ArcGIS Pro's engine draws them (its print service's own lengths, widths and shapes).
#[test]
fn simple_symbols_are_as_long_wide_and_far_apart_as_arcgis_draws_them() {
    let made = |s: Value, g: &str| {
        let mut notes = Notes::default();
        let v = draw::renderer(&json!({"type": "simple", "symbol": s}), g, &mut notes);
        assert!(notes.said.is_empty(), "{:?}", notes.said);
        v["symbol"]["symbol"]["symbolLayers"].clone()
    };
    let line =
        |style: &str, w: f64| made(json!({"type": "esriSLS", "style": style, "color": [0, 0, 0, 255], "width": w}), "esriGeometryPolyline");
    let dash = |style: &str, w: f64| line(style, w)[0]["effects"][0]["dashTemplate"].clone();
    // In the line's widths, a thin line's too.
    assert_eq!(dash("esriSLSDash", 0.5), json!([1.5, 1.0]));
    assert_eq!(dash("esriSLSDashDot", 2.0), json!([6.0, 4.0, 2.0, 4.0]));
    assert!(line("esriSLSSolid", 2.0)[0].get("effects").is_none());
    let hatch = made(json!({"type": "esriSFS", "style": "esriSFSDiagonalCross", "color": [0, 0, 0, 255]}), "esriGeometryPolygon");
    let lines = hatch.as_array().unwrap();
    assert_eq!(
        lines.iter().map(|l| (l["rotation"].as_f64(), l["separation"].as_f64())).collect::<Vec<_>>(),
        [(Some(45.0), Some(5.25)), (Some(-45.0), Some(5.25))]
    );
    // A cross has an area of its own, filled.
    let cross = made(json!({"type": "esriSMS", "style": "esriSMSCross", "color": [9, 0, 0, 255], "size": 10}), "esriGeometryPoint");
    let graphic = &cross[0]["markerGraphics"][0];
    assert_eq!(graphic["geometry"]["rings"][0].as_array().unwrap().len(), 13);
    assert_eq!(graphic["symbol"]["symbolLayers"][0]["type"], "CIMSolidFill");
}

/// ArcGIS draws unique values class by class; a layer published from ArcMap doesn't.
#[test]
fn unique_values_draw_class_by_class() {
    let of = |more: Value| {
        let mut def = json!({"drawingInfo": {"renderer": {"type": "uniqueValue", "field1": "KIND",
            "uniqueValueInfos": [{"value": "a", "symbol": dot(10)}]}}});
        def.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let (maps, report) = read(&web_map(json!([towns(json!({"layerDefinition": def}))])));
        assert!(report.notes.is_empty(), "{:?}", report.notes);
        maps[0].layers[1].style.class_order
    };
    use crate::ClassOrder::{Features, LastOnTop};
    assert_eq!(of(json!({})), Some(LastOnTop));
    assert_eq!(of(json!({"currentVersion": 11.5, "canModifyLayer": true})), Some(LastOnTop));
    assert_eq!(of(json!({"currentVersion": 10.61, "canModifyLayer": true})), Some(Features));
    assert_eq!(of(json!({"currentVersion": 10.61, "canModifyLayer": true, "cimVersion": "2.2.0"})), Some(LastOnTop));
}

#[test]
fn several_fields_are_split_at_their_delimiter() {
    let r = json!({"type": "uniqueValue", "field1": "A", "field2": "B", "fieldDelimiter": ", ",
        "uniqueValueInfos": [{"value": "x, y", "symbol": dot(10)}]});
    let mut notes = Notes::default();
    let v = draw::renderer(&r, "esriGeometryPoint", &mut notes);
    assert_eq!(v["fields"], json!(["A", "B"]));
    assert_eq!(v["groups"][0]["classes"][0]["values"][0]["fieldValues"], json!(["x", "y"]));
}

#[test]
fn values_colour_and_size_a_layer() {
    let r = json!({"type": "classBreaks", "field": "POP", "minValue": -9e99, "classBreakInfos": [{"classMaxValue": 9e99, "symbol": dot(1)}],
        "visualVariables": [{"type": "colorInfo", "field": "POP", "stops": [{"value": 0, "color": [0, 0, 0, 255]}, {"value": 10, "color": [250, 0, 0, 255]}]}]});
    let (maps, _) = read(&web_map(json!([towns(json!({"layerDefinition": {"drawingInfo": {"renderer": r}}}))])));
    let Some(Renderer::Graduated { field, symbols, .. }) = &maps[0].layers[1].style.renderer else { panic!() };
    assert_eq!(field, "POP");
    let (first, middle, last) = (symbols[0].fill.r(), symbols[symbols.len() / 2].fill.r(), symbols[symbols.len() - 1].fill.r());
    assert!(first == 0 && (120..132).contains(&middle) && last == 250, "{first} {middle} {last}");
    let mut notes = Notes::default();
    let v = json!({"type": "simple", "symbol": dot(1), "visualVariables": [
        {"type": "sizeInfo", "field": "POP", "minSize": 4, "maxSize": 20, "minDataValue": 1, "maxDataValue": 9},
        {"type": "sizeInfo", "target": "outline", "valueExpression": "$view.scale", "stops": [{"value": 1, "size": 1}]}]});
    let v = draw::renderer(&v, "esriGeometryPoint", &mut notes);
    assert_eq!(v["visualVariables"].as_array().unwrap().len(), 1);
    assert_eq!((v["visualVariables"][0]["maxSize"].as_f64(), notes.said.len()), (Some(20.0), 1));
}

#[test]
fn labels_read_a_servers_expression_or_arcade() {
    let class = |l: Value| {
        let mut notes = Notes::default();
        let made = labels::classes(&[l], "esriGeometryPoint", &mut notes);
        (made[0].clone(), notes.said.len())
    };
    let (c, said) = class(
        json!({"labelExpression": "[A B] CONCAT \" (\" CONCAT [C] CONCAT \")\"", "labelPlacement": "esriServerPointLabelPlacementAboveCenter",
        "symbol": {"type": "esriTS", "color": [1, 2, 3, 255], "font": {"family": "Arial", "size": 9, "weight": "bold"}}}),
    );
    assert_eq!(c["expression"], "$feature[\"A B\"] + \" (\" + $feature[\"C\"] + \")\"");
    assert_eq!((c["maplexLabelPlacementProperties"]["pointPlacementMethod"].as_str(), said), (Some("NorthOfPoint"), 0));
    let (c, _) = class(json!({"labelExpressionInfo": {"value": "{NAME}!"}}));
    assert_eq!(c["expression"], "$feature[\"NAME\"] + \"!\"");
    // One that computes isn't made up.
    let (c, _) = class(json!({"labelExpression": "ROUND([A], 2)"}));
    assert_eq!(c["expressionEngine"], "VBScript");
}

#[test]
fn a_layers_own_features_come_with_it() {
    let square = |x: f64, y: f64, s: f64| json!([[x, y], [x, y + s], [x + s, y + s], [x + s, y], [x, y]]);
    let mut hole = square(1.0, 1.0, 2.0);
    hole.as_array_mut().unwrap().reverse();
    let c = json!({"layers": [{"layerDefinition": {"name": "Notes", "geometryType": "esriGeometryPolygon", "objectIdField": "OID",
            "fields": [{"name": "OID", "type": "esriFieldTypeOID"}, {"name": "WHEN", "type": "esriFieldTypeDate", "alias": "When"}]},
        "featureSet": {"geometryType": "esriGeometryPolygon", "features": [
            {"attributes": {"OID": 1, "WHEN": 86_400_000}, "geometry": {"rings": [square(0.0, 0.0, 9.0), hole], "spatialReference": {"wkid": 102100}},
                "symbol": {"type": "esriSFS", "style": "esriSFSSolid", "color": [7, 0, 0, 255]}},
            {"attributes": {"OID": 2}, "geometry": {"rings": [square(20.0, 0.0, 5.0)], "spatialReference": {"wkid": 102100}},
                "symbol": {"type": "esriSFS", "style": "esriSFSSolid", "color": [8, 0, 0, 255]}}]}}]});
    let (maps, report) =
        read(&web_map(json!([{"id": "n", "title": "My notes", "layerType": "ArcGISFeatureLayer", "featureCollection": c}])));
    let l = &maps[0].layers[1];
    let Source::Features(ds) = &l.source else { panic!() };
    assert_eq!((l.name.as_str(), ds.features.len(), ds.geometry_type), ("My notes", 2, GeometryType::Polygon));
    assert_eq!(ds.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["OID", "WHEN", "Symbol"]);
    assert_eq!(ds.held_in, rustgis_data::raster::Crs::WebMercator);
    let row = ds.features.iter().next().unwrap();
    assert!(matches!(&row.geometry, Some(rustgis_data::Geometry::Polygon(p)) if p.len() == 1 && p[0].len() == 2));
    assert!(matches!(&l.style.renderer, Some(Renderer::Unique { classes, .. }) if classes.len() == 2));
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    // The collection alone, as an item holds one.
    let (maps, _) = read(&c);
    assert_eq!(maps[0].layers[0].name, "Notes");
}

#[test]
fn a_services_layers_are_a_tree() {
    let (maps, report) = read(&json!({"url": "https://e.org/arcgis/rest/services/w/MapServer", "layers": [
        {"id": 0, "name": "Water", "type": "Group Layer", "parentLayer": null, "subLayers": [{"id": 1, "name": "Wells"}], "defaultVisibility": true},
        {"id": 1, "name": "Wells", "type": "Feature Layer", "parentLayer": {"id": 0, "name": "Water"}, "geometryType": "esriGeometryPoint",
            "definitionExpression": "", "defaultVisibility": false, "minScale": 5000,
            "drawingInfo": {"renderer": {"type": "simple", "symbol": dot(3)}, "transparency": 10, "labelingInfo": null},
            "fields": [{"name": "ID", "type": "esriFieldTypeOID", "alias": "ID"}, {"name": "NM", "type": "esriFieldTypeString", "alias": "Name"}],
            "capabilities": "Map,Query,Data", "supportsStatistics": true},
        {"id": 2, "name": "Hill", "type": "Raster Layer", "parentLayer": null, "defaultVisibility": true}]}));
    let m = &maps[0];
    assert_eq!(m.groups.len(), 1);
    assert_eq!(
        m.layers.iter().map(|l| (l.name.as_str(), l.group, l.checked)).collect::<Vec<_>>(),
        [("Wells", Some(0), false), ("Hill", None, true)]
    );
    assert_eq!((m.layers[0].style.transparency, m.layers[0].aliases.clone()), (Some(10.0), vec![("NM".to_string(), "Name".to_string())]));
    assert!(matches!(&m.layers[1].source, Source::ArcGis { layer, .. } if layer == "map:2"));
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

#[test]
fn what_isnt_read_is_named_with_its_code() {
    let (_, report) = read(&web_map(json!([
        towns(json!({"sparkle": 5, "refreshInterval": 1, "blendMode": "multiply"})),
        {"id": "s", "title": "City", "layerType": "ArcGISSceneServiceLayer", "url": "https://e.org/x/SceneServer"},
        {"id": "m", "title": "All", "layerType": "ArcGISMapServiceLayer", "url": "https://e.org/arcgis/rest/services/m/MapServer", "visibleLayers": [1, 2]}])));
    let codes: Vec<_> = report.notes.iter().map(|n| (n.layer.as_str(), n.loss)).collect();
    for want in [("Towns", LossCode::DroppedArcgisSetting), ("City", LossCode::DroppedArcgis3d), ("All", LossCode::DroppedArcgisLayer)] {
        assert!(codes.contains(&(want.0, Some(want.1))), "{want:?} in {:?}", report.notes);
    }
    assert!(report.notes.iter().any(|n| n.text.contains("sparkle")));
}

#[test]
fn an_answer_that_is_an_error_says_so() {
    let (mut report, mut images) = (Report::default(), |_: &str, _: Option<&crate::qgis::SvgColours>| Err(("unused", false)));
    let e = crate::cim::read_projects(br#"{"error": {"code": 400, "message": "Item gone"}}"#, "", &mut images, &mut report).unwrap_err();
    assert!(e.contains("Item gone"), "{e}");
}

/// Reads every `.json` of the folder `RUSTGIS_WEB_MAPS` names, and lists what is lost.
#[test]
#[ignore = "needs a folder of web maps"]
fn corpus() {
    let Ok(root) = std::env::var("RUSTGIS_WEB_MAPS") else { return };
    let mut said = std::collections::BTreeMap::<String, usize>::new();
    let (mut read, mut layers, mut clean) = (0, 0, 0);
    for e in std::fs::read_dir(root).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json")) {
        let mut report = Report::default();
        let mut images = |b: &str, _: Option<&crate::qgis::SvgColours>| {
            let _ = b;
            Err(("not decoded here", false))
        };
        match crate::cim::read_projects(&std::fs::read(e.path()).unwrap(), "", &mut images, &mut report) {
            Ok(maps) => {
                read += 1;
                layers += maps.iter().map(|m| m.layers.len()).sum::<usize>();
                clean += usize::from(report.notes.is_empty());
            }
            Err(why) => *said.entry(format!("ERROR {why}")).or_default() += 1,
        }
        for n in report.notes {
            *said.entry(format!("{} {}", n.loss.map_or("-", |l| l.spec().id), n.text)).or_default() += n.count;
        }
    }
    let mut said: Vec<_> = said.into_iter().collect();
    said.sort_by_key(|s| std::cmp::Reverse(s.1));
    println!("{read} read, {clean} with no loss, {layers} layers");
    said.iter().take(80).for_each(|(t, n)| println!("{n:6} {t}"));
}

#[test]
fn a_pop_up_is_read_in_both_its_forms() {
    use crate::popup::{Part, Popup};
    let popup = |p: Value| -> (Popup, Vec<String>) {
        let (maps, report) = read(&web_map(json!([towns(json!({"popupInfo": p}))])));
        let l = maps[0].layers.iter().find(|l| l.name == "Towns").unwrap();
        (l.popup.clone().unwrap(), report.notes.iter().map(|n| n.text.clone()).collect())
    };
    let fields = json!([{"fieldName": "NAME", "label": "Name", "visible": true},
        {"fieldName": "POP", "label": "People", "visible": true, "format": {"places": 1, "digitSeparator": true}},
        {"fieldName": "ID", "visible": false, "format": {"dateFormat": "longDate"}}]);
    let picture = json!({"type": "image", "title": "Seal", "value": {"sourceURL": "https://e.org/{NAME}.png", "linkURL": "https://e.org"}});
    let (p, notes) =
        popup(json!({"title": "{NAME}", "description": null, "fieldInfos": fields, "mediaInfos": [picture], "showAttachments": false}));
    assert_eq!(p.title, "{NAME}");
    let [Part::Fields { rows, .. }, Part::Image { title, url, .. }] = p.parts.as_slice() else { panic!("{p:?}") };
    assert_eq!(
        rows.iter().map(|r| (r.field.as_str(), r.label.as_str(), r.format.as_str())).collect::<Vec<_>>(),
        [("NAME", "Name", ""), ("POP", "People", "#,##0.0")]
    );
    assert_eq!((title.as_str(), url.as_str()), ("Seal", "https://e.org/{NAME}.png"));
    assert_eq!(notes, [""; 0]);

    let (p, notes) = popup(json!({"title": "T", "fieldInfos": fields, "description": "About {NAME}",
        "expressionInfos": [{"name": "x", "title": "Twice", "expression": "$feature.POP * 2"}],
        "popupElements": [{"type": "text"}, {"type": "fields", "title": "More", "fieldInfos": [{"fieldName": "expression/x", "visible": true}]},
            {"type": "expression", "expressionInfo": {"expression": "'a'"}}]}));
    assert_eq!((p.scripts.len(), p.parts.len()), (1, 3), "{p:?}");
    assert!(matches!(&p.parts[1], Part::Fields { title, rows } if title == "More" && rows[0].field == "expression/x"));
    assert_eq!(notes, [""; 0]);

    let (_, mut notes) = popup(json!({"title": "T", "sparkle": 1, "showAttachments": true,
        "fieldInfos": [{"fieldName": "D", "visible": true, "format": {"dateFormat": "longDate"}}],
        "mediaInfos": [{"type": "piechart", "value": {"fields": ["A"]}}]}));
    notes.sort();
    assert_eq!(
        notes,
        [
            "a chart in its pop-up",
            "its pop-up's sparkle, not read",
            "the attachments its pop-up shows",
            "the way its pop-up writes dates, written as RustGIS writes them"
        ]
    );
}

#[test]
fn features_own_symbols_go_before_their_layers_renderer() {
    let feature = |symbol: Value| json!({"geometry": {"x": 1, "y": 2}, "attributes": {"T": 0}, "symbol": symbol});
    let map = |features: Value| {
        web_map(json!([{"title": "Notes", "featureCollection": {"layers": [{
            "layerDefinition": {"geometryType": "esriGeometryPoint", "drawingInfo": {"renderer": {"type": "simple", "symbol": dot(9)}}},
            "featureSet": {"geometryType": "esriGeometryPoint", "features": features, "spatialReference": {"wkid": 4326}}}]}}]))
    };
    let (maps, report) = read(&map(json!([feature(dot(1)), feature(Value::Null), feature(dot(2))])));
    let l = maps[0].layers.iter().find(|l| l.name == "Notes").unwrap();
    let Source::Features(ds) = &l.source else { panic!() };
    let Some(r) = &l.style.renderer else { panic!() };
    let fill = |row: usize| r.symbol_for(ds, row).fill.r();
    assert_eq!([fill(0), fill(1), fill(2)], [1, 9, 2]);
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    // Symbols fixed by the layer's renderer.
    let mut fixed = map(json!([feature(dot(1))]));
    fixed["operationalLayers"][0]["featureCollection"]["layers"][0]["layerDefinition"]["drawingInfo"]["fixedSymbols"] = json!(true);
    let (maps, report) = read(&fixed);
    let l = maps[0].layers.iter().find(|l| l.name == "Notes").unwrap();
    assert!(matches!(&l.style.renderer, Some(Renderer::Single(s)) if s.fill.r() == 9));
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

#[test]
fn a_services_reference_scale_is_its_symbols() {
    let layer = |scaled: bool, scale: f64| {
        let v = json!({"id": 0, "name": "Wells", "type": "Feature Layer", "geometryType": "esriGeometryPoint", "referenceScale": scale,
            "url": "https://e.org/arcgis/rest/services/W/MapServer/0",
            "drawingInfo": {"renderer": {"type": "simple", "symbol": dot(1)}, "scaleSymbols": scaled}});
        let (maps, report) = read(&json!({"url": "https://e.org/arcgis/rest/services/W/MapServer", "layers": [v]}));
        assert!(report.notes.is_empty(), "{:?}", report.notes);
        maps[0].layers[0].style.reference_scale
    };
    assert_eq!(layer(true, 50_000.0), Some(50_000.0 * crate::cim::ARCGIS_SCALE));
    assert_eq!((layer(true, 0.0), layer(false, 50_000.0)), (None, None));
}

#[test]
fn a_map_service_draws_its_classes_by_value() {
    let order = |renderer: Value| {
        let v = json!({"id": 0, "name": "Wells", "type": "Feature Layer", "geometryType": "esriGeometryPoint", "canModifyLayer": false,
            "drawingInfo": {"renderer": renderer}});
        read(&json!({"url": "https://e.org/arcgis/rest/services/W/MapServer", "layers": [v]})).0[0].layers[0].style.class_order
    };
    let breaks = json!({"type": "classBreaks", "field": "N", "classBreakInfos": [{"classMaxValue": 5, "symbol": dot(1)}]});
    assert_eq!(order(breaks), Some(crate::ClassOrder::FirstOnTop));
    assert_eq!(order(json!({"type": "simple", "symbol": dot(1)})), Some(crate::ClassOrder::Features));
    let values = |all: [&str; 2]| {
        let all = all.map(|v| json!({"value": v, "symbol": dot(1)}));
        json!({"type": "uniqueValue", "field1": "KIND", "uniqueValueInfos": all})
    };
    assert_eq!(order(values(["1", "0"])), Some(crate::ClassOrder::FirstOnTop));
    assert_eq!(order(values(["0", "1"])), Some(crate::ClassOrder::LastOnTop));
}

#[test]
fn a_picture_cut_to_whole_points_is_as_large_as_its_image() {
    use base64::Engine as _;
    let sized = |pixels: u32, points: i32| {
        let mut head = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        head.extend([pixels.to_be_bytes(), pixels.to_be_bytes()].concat());
        let data = base64::engine::general_purpose::STANDARD.encode(head);
        let s = json!({"type": "esriPMS", "imageData": data, "contentType": "image/png", "width": points, "height": points});
        let made = draw::renderer(&json!({"type": "simple", "symbol": s}), "esriGeometryPoint", &mut Notes::default());
        made["symbol"]["symbol"]["symbolLayers"][0]["size"].as_f64()
    };
    assert_eq!((sized(23, 17), sized(32, 24), sized(32, 12)), (Some(17.25), Some(24.0), Some(12.0)));
}
