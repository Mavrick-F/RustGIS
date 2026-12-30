//! Hand-written examples from the CIM v2/v3 document and symbol specifications.
use super::*;
use crate::Project;
use rustgis_map::{Renderer, Rgba};
use serde_json::json;

pub(super) struct Folder(pub(super) std::path::PathBuf);
impl Folder {
    pub(super) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustgis-cim-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("towns.geojson"),r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Lima","n":7},"geometry":{"type":"Point","coordinates":[-77,-12]}}]}"#).unwrap();
        Self(dir)
    }
    fn params(&self, layer: Value) -> Value {
        json!({"dir":self.0,"text":json!({"type":"CIMLayerDocument","version":"3.2.0","layers":["CIMPATH=map/towns.json"],"layerDefinitions":[layer]}).to_string()})
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn layer() -> Value {
    json!({"type":"CIMFeatureLayer","uRI":"CIMPATH=map/towns.json","name":"Towns","featureTable":{
        "type":"CIMFeatureTable","dataConnection":{"type":"CIMStandardDataConnection","workspaceFactory":"FileSystem","workspaceConnectionString":"DATABASE=.","dataset":"towns.geojson"}
    }})
}

fn symbol() -> Value {
    json!({"type":"CIMSymbolReference","symbol":{"type":"CIMPointSymbol","symbolLayers":[
        {"type":"CIMVectorMarker","enable":true,"size":9,"markerGraphics":[{"type":"CIMMarkerGraphic","symbol":{"type":"CIMPolygonSymbol","symbolLayers":[
            {"type":"CIMSolidFill","color":{"type":"CIMRGBColor","values":[20,60,120,100]}},
            {"type":"CIMSolidStroke","width":1.5,"color":{"type":"CIMRGBColor","values":[10,20,30,100]}}
        ]}}]}
    ]}})
}

#[test]
fn arcgis_no_renderer_opens_data_and_undo_removes_the_map() {
    let f = Folder::new("default");
    let mut s = Session::new(Project::default());
    let maps = s.project.maps.len();
    let out = s.run(ID, &f.params(layer())).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
    assert_eq!(s.project.maps.len(), maps + 1);
    assert!(s.undo());
    assert_eq!(s.project.maps.len(), maps);
}

#[test]
fn arcgis_map_groups_and_symbol_on_background_copy() {
    use crate::cmd::reads;
    use rustgis_analysis::control::Control;
    let f = Folder::new("map");
    let mut towns = layer();
    towns["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":symbol()});
    let doc = json!({"type":"CIMMapDocument","mapDefinition":{"type":"CIMMap","name":"Places","layers":["CIMPATH=group"]},
        "layerDefinitions":[{"type":"CIMGroupLayer","name":"Places group","uRI":"CIMPATH=group","layers":["CIMPATH=map/towns.json"]},towns]});
    let path = f.0.join("Places.mapx");
    std::fs::write(&path, doc.to_string()).unwrap();
    let mut s = Session::new(Project::default());
    let p = json!({"path":path});
    let before = s.project.maps.len();
    let read = reads::read_ahead(&mut s, ID, &p).unwrap();
    assert!(read.reads());
    let done = read.run(&Control::new()).unwrap();
    assert_eq!(s.project.maps.len(), before);
    let out = reads::read_land(&mut s, done).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(s.map().name, "Places");
    assert_eq!(s.map().groups.len(), 1);
    let sym = s.map().layer_by_name("Towns").unwrap().renderer.base_symbol();
    assert_eq!(sym.fill, Rgba::rgb(20, 60, 120));
    assert_eq!(sym.stroke, Rgba::rgb(10, 20, 30));
    assert_eq!((sym.size, sym.stroke_width), (12., 2.));
    assert!(s.undo());
    assert_eq!(s.project.maps.len(), before);
    let read = reads::read_ahead(&mut s, ID, &p).unwrap();
    let control = Control::stoppable();
    control.cancel();
    assert!(read.run(&control).and_then(|done| reads::read_land(&mut s, done)).is_err());
    assert_eq!(s.project.maps.len(), before);
}

#[test]
fn arcgis_feature_dataset_json() {
    let f = Folder::new("dataset-json");
    let mut towns = layer();
    let connection = &mut towns["featureTable"]["dataConnection"];
    connection["type"] = json!("CIMFeatureDatasetDataConnection");
    connection["featureDataset"] = json!("Places");
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(towns.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);

    let connection = &mut towns["featureTable"]["dataConnection"];
    connection["workspaceFactory"] = json!("FileGDB");
    connection["workspaceConnectionString"] = json!("DATABASE=missing.gdb");
    connection["dataset"] = json!("Towns");
    let out = s.run(ID, &f.params(towns)).unwrap();
    assert_eq!(out["notes"].as_array().unwrap().len(), 1);
    assert!(out["notes"][0]["text"].as_str().unwrap().contains("error.file-not-found"));
}

#[test]
fn arcgis_feature_dataset_xml() {
    let f = Folder::new("dataset-xml");
    let xml = r#"<CIMLayerDocument xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
        <LayerDefinitions xsi:type="ArrayOfCIMLayer"><CIMLayer xsi:type="CIMFeatureLayer">
        <Name>Towns</Name><FeatureTable><DataConnection xsi:type="CIMFeatureDatasetDataConnection">
        <WorkspaceConnectionString>DATABASE=.</WorkspaceConnectionString><WorkspaceFactory>FileSystem</WorkspaceFactory>
        <FeatureDataset>Places</FeatureDataset><Dataset>towns.geojson</Dataset>
        </DataConnection></FeatureTable></CIMLayer></LayerDefinitions></CIMLayerDocument>"#;
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &json!({"text":xml,"dir":f.0})).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
}

#[test]
fn arcgis_xml_base64() {
    let f = Folder::new("xml");
    let xml = r#"<CIMLayerDocument xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
        <Version>2.9</Version><Layers xsi:type="ArrayOfString"><String>a</String></Layers>
        <LayerDefinitions xsi:type="ArrayOfCIMLayer"><CIMLayer xsi:type="CIMFeatureLayer">
        <URI>a</URI><Name>Towns</Name><FeatureTable><DataConnection xsi:type="CIMStandardDataConnection">
        <WorkspaceConnectionString>DATABASE=.</WorkspaceConnectionString><WorkspaceFactory>FileSystem</WorkspaceFactory>
        <Dataset>towns.geojson</Dataset></DataConnection></FeatureTable></CIMLayer></LayerDefinitions></CIMLayerDocument>"#;
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &json!({"data":base64::engine::general_purpose::STANDARD.encode(xml),"dir":f.0})).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
}

#[test]
fn arcgis_coverage_keeps_exact_count() {
    let f = Folder::new("extras");
    let mut towns = layer();
    towns["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":symbol()});
    towns["extras"] = Value::Array(vec![json!({"type":"CIMUnknown"}); 10003]);
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(towns)).unwrap();
    assert_eq!(out["notes"].as_array().unwrap().len(), 1);
    assert_eq!(out["notes"][0]["count"], 10003);
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-setting");
    assert_eq!(out["notes"][0]["layer"], "Towns");
}

#[test]
fn arcgis_popup_has_its_own_loss_code() {
    let f = Folder::new("count");
    let mut towns = layer();
    towns["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":symbol()});
    towns["popupInfo"] = json!({"type":"CIMPopupInfo"});

    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(towns)).unwrap();
    let notes = out["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["loss"], "dropped.arcgis-popup");
    assert_eq!(notes[0]["count"], 1);
    assert_eq!(notes[0]["layer"], "Towns");
    assert!(s.losses_given().iter().any(|(loss, _)| loss.spec().id == "dropped.arcgis-popup"));
}

#[test]
fn arcgis_classification_and_expressions() {
    let f = Folder::new("classes");
    let mut towns = layer();
    let mut s = Session::new(Project::default());
    towns["renderer"] = json!({"type":"CIMClassBreaksRenderer","field":"n","minimumBreak":0,
        "breaks":[{"type":"CIMClassBreak","upperBound":5,"symbol":symbol()},{"type":"CIMClassBreak","upperBound":10,"symbol":symbol()}]});
    let out = s.run(ID, &f.params(towns.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert!(matches!(&s.map().layer_by_name("Towns").unwrap().renderer,Renderer::Graduated{breaks,..} if breaks==&[5.,10.]));
    towns["renderer"] = json!({"type":"CIMUniqueValueRenderer","fields":["name"],"groups":[{"type":"CIMUniqueValueGroup","classes":[
        {"type":"CIMUniqueValueClass","values":[{"type":"CIMUniqueValue","fieldValues":["Lima"]}],"symbol":symbol()}]}]});
    for expr in [None, Some("$feature.name"), Some("$feature['name'] + '-' + $feature.n")] {
        if let Some(expr) = expr {
            towns["renderer"]["valueExpressionInfo"] = json!({"type":"CIMExpressionInfo","expression":expr})
        }
        let out = s.run(ID, &f.params(towns.clone())).unwrap();
        assert_eq!(out["notes"], json!([]));
        let l = s.map().layer_by_name("Towns").unwrap();
        let Renderer::Unique { field, expression, classes, .. } = &l.renderer else { panic!("missing renderer") };
        assert_eq!(classes[0].0, "Lima");
        if expr.is_some_and(|e| e.contains('+')) {
            let value = rustgis_data::query::parse(expression.as_ref().unwrap(), &l.dataset).unwrap();
            assert_eq!(rustgis_data::query::value(&value, &l.dataset, 0, &Default::default()).to_string(), "Lima-7");
        } else {
            assert_eq!(field, "name")
        }
    }
    towns["renderer"]["valueExpressionInfo"]["expression"] = json!("Upper($feature.name)");
    let out = s.run(ID, &f.params(towns)).unwrap();
    assert!(
        out["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["layer"] == "Towns" && n["loss"] == "dropped.arcgis-expression" && n["count"] == 1)
    );
}

#[test]
fn arcgis_refuses_oversize_and_deep_documents() {
    let mut s = Session::new(Project::default());
    let maps = s.project.maps.len();
    for text in [" ".repeat(cim::MAX_BYTES + 1), "[".repeat(50), "<a>".repeat(50) + &"</a>".repeat(50)] {
        let p = json!({"text":text});
        if p["text"].as_str().unwrap().len() > cim::MAX_BYTES {
            assert!(matches!(crate::cmd::reads::read_ahead(&mut s,ID,&p),Err(e) if e.contains(cim::TOO_LARGE)));
        }
        assert!(s.run(ID, &p).unwrap_err().contains(cim::TOO_LARGE));
    }
    assert_eq!(s.project.maps.len(), maps);
}

#[test]
fn arcgis_cancels_between_layer_definitions_before_making_a_map() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    struct Stop(AtomicBool);
    impl rustgis_data::progress::Probe for Stop {
        fn begin(&self, _: u64) {}
        fn advance(&self, _: u64) {
            self.0.store(true, Ordering::SeqCst);
        }
        fn cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }
    let mut s = Session::new(Project::default());
    let before = s.project.maps.len();
    let probe = Arc::new(Stop(AtomicBool::new(false)));
    let _installed = rustgis_data::progress::install(Some(probe.clone()));
    let doc = json!({"type":"CIMLayerDocument","layerDefinitions":[layer(),layer()]});
    let error = s.run(ID, &json!({"text":doc.to_string()})).unwrap_err();
    assert!(probe.0.load(Ordering::SeqCst));
    assert!(error.contains(&rustgis_data::DataError::Cancelled.to_string()), "{error}");
    assert_eq!(s.project.maps.len(), before);
}

#[test]
fn arcgis_missing_data_keeps_plain_line_and_polygon() {
    let mut s = Session::new(Project::default());
    for (kind, paint) in [("CIMLineSymbol", "CIMSolidStroke"), ("CIMPolygonSymbol", "CIMSolidFill")] {
        let mut towns = layer();
        let mut part = json!({"type":paint,"color":{"type":"CIMRGBColor","values":[20,30,40,50]}});
        if paint == "CIMSolidStroke" {
            part["width"] = json!(3)
        }
        towns["renderer"] =
            json!({"type":"CIMSimpleRenderer","symbol":{"type":"CIMSymbolReference","symbol":{"type":kind,"symbolLayers":[part]}}});
        let doc = json!({"type":"CIMLayerDocument","layerDefinitions":[towns]});
        let out = s.run(ID, &json!({"text":doc.to_string()})).unwrap();
        assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-layer");
        let l = s.map().layer_by_name("Towns").unwrap();
        assert_eq!(l.dataset.features.len(), 0);
        let sym = l.renderer.base_symbol();
        if kind == "CIMLineSymbol" {
            assert_eq!(sym.stroke_width, 4.);
            assert_eq!(sym.stroke, Rgba::new(20, 30, 40, 128));
        } else {
            assert_eq!(sym.fill, Rgba::new(20, 30, 40, 128))
        }
    }
}

#[test]
fn arcgis_unsupported_marker_and_clipped_size_are_counted() {
    let f = Folder::new("marker");
    let mut l = layer();
    let mut marker = symbol();
    marker["symbol"]["symbolLayers"][0]["size"] = json!(1e100);
    marker["symbol"]["symbolLayers"].as_array_mut().unwrap().push(json!({"type":"CIMPictureMarker"}));
    l["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":marker});
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(l)).unwrap();
    for code in ["approximated.arcgis-symbol", "dropped.arcgis-symbol"] {
        assert!(out["notes"].as_array().unwrap().iter().any(|n| n["layer"] == "Towns" && n["loss"] == code && n["count"] == 1));
    }
}

#[test]
fn arcgis_review_omitted_zero_is_a_break_but_invalid_bounds_are_not() {
    let f = Folder::new("bounds");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["renderer"] = json!({"type":"CIMClassBreaksRenderer","field":"n","minimumBreak":-10,
        "breaks":[{"type":"CIMClassBreak","label":"Nonpositive","symbol":symbol()},
                  {"type":"CIMClassBreak","upperBound":10,"symbol":symbol()}]});
    let out = s.run(ID, &f.params(towns.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert!(matches!(&s.map().layer_by_name("Towns").unwrap().renderer,
        Renderer::Graduated{breaks,class_labels,..} if breaks == &[0.,10.] && class_labels[&0]=="Nonpositive"));
    for bad in [Value::Null, json!("unknown")] {
        towns["renderer"]["breaks"][0]["upperBound"] = bad;
        let out = s.run(ID, &f.params(towns.clone())).unwrap();
        assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-symbol");
        assert_eq!(out["notes"][0]["count"], 1);
        assert!(matches!(&s.map().layer_by_name("Towns").unwrap().renderer,
            Renderer::Graduated{breaks,..} if breaks == &[10.]));
    }
}

#[test]
fn arcgis_review_omitted_minimum_defaults_to_zero() {
    let f = Folder::new("min");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["renderer"] = json!({"type":"CIMClassBreaksRenderer","field":"n","breaks":[{"upperBound":10,"symbol":symbol()}]});
    let out = s.run(ID, &f.params(towns)).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert!(matches!(&s.map().layer_by_name("Towns").unwrap().renderer,Renderer::Graduated{min,..} if *min==0.));
}

fn check_visibility_notes(out: &Value, visible: bool) {
    let notes = out["notes"].as_array().unwrap();
    if visible {
        assert!(notes.is_empty(), "{notes:?}");
    } else {
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0]["layer"], "Towns");
        assert_eq!(notes[0]["count"], 1);
        assert_eq!(notes[0]["loss"], "approximated.arcgis-symbol");
    }
}

#[test]
fn arcgis_review_hidden_default_stays_hidden() {
    let f = Folder::new("fallback");
    let mut s = Session::new(Project::default());
    for (use_it, visible) in [(true, false), (false, true), (true, true)] {
        let mut towns = layer();
        towns["renderer"] = json!({"type":"CIMUniqueValueRenderer","fields":["name"],"groups":[{"classes":[
            {"values":[{"fieldValues":["Oslo"]}],"symbol":symbol()}]}],"defaultSymbol":symbol(),
            "useDefaultSymbol":use_it,"isDefaultSymbolVisible":visible});
        let out = s.run(ID, &f.params(towns)).unwrap();
        let layer = s.map().layer_by_name("Towns").unwrap();
        let paint = layer.renderer.symbol_for(&layer.dataset, 0);
        assert_eq!(paint.fill.a() > 0, use_it && visible);
        assert_eq!(paint.stroke.a() > 0, use_it && visible);
        check_visibility_notes(&out, use_it && visible);
    }
}

#[test]
fn arcgis_review_hidden_value_and_break_draw_no_ink() {
    let f = Folder::new("hidden");
    let mut s = Session::new(Project::default());
    for visible in [false, true] {
        for renderer in [
            json!({"type":"CIMUniqueValueRenderer","fields":["name"],"groups":[{"classes":[
                {"visible":visible,"values":[{"fieldValues":["Lima"]}],"symbol":symbol()}]}]}),
            json!({"type":"CIMClassBreaksRenderer","field":"n","minimumBreak":0,
                "breaks":[{"upperBound":10,"visible":visible,"symbol":symbol()}]}),
        ] {
            let mut towns = layer();
            towns["renderer"] = renderer;
            let out = s.run(ID, &f.params(towns)).unwrap();
            check_visibility_notes(&out, visible);
            let layer = s.map().layer_by_name("Towns").unwrap();
            let paint = layer.renderer.symbol_for(&layer.dataset, 0);
            assert_eq!(paint.fill.a() > 0, visible);
            assert_eq!(paint.stroke.a() > 0, visible);
        }
    }
}

#[test]
fn arcgis_only_reports_settings_that_affect_drawing() {
    let f = Folder::new("drawing");
    let mut towns = layer();
    towns["metadataURI"] = json!("CIMPATH=metadata/towns.xml");
    towns["expanded"] = json!(true);
    towns["featureTable"]["editable"] = json!(false);
    towns["featureTable"]["useSubtypeValue"] = json!(false);
    towns["featureTable"]["subtypeValue"] = json!(42);
    towns["labelVisibility"] = json!(false);
    towns["minScale"] = json!(0);
    towns["renderer"] = json!({"type":"CIMSimpleRenderer","patch":"Default","symbol":symbol()});
    towns["renderer"]["symbol"]["symbol"]["symbolLayers"][0]["rotation"] = json!(0);
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(towns.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));

    towns["minScale"] = json!(50000);
    towns["featureTable"]["definitionExpression"] = json!("n > 1");
    towns["renderer"]["symbol"]["symbol"]["symbolLayers"][0]["rotation"] = json!(45);
    let out = s.run(ID, &f.params(towns)).unwrap();
    let notes = out["notes"].as_array().unwrap();
    for key in ["minScale", "definitionExpression", "rotation"] {
        assert!(notes.iter().any(|n| n["text"] == key && n["count"] == 1 && n["loss"] == "dropped.arcgis-setting"), "{notes:?}");
    }
}

#[test]
fn arcgis_review_neutral_properties_and_active_settings() {
    let f = Folder::new("neutral");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["selectable"] = json!(true);
    towns["refreshRate"] = json!(0);
    towns["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":symbol()});
    towns["renderer"]["symbol"]["minScale"] = json!(0);
    let out = s.run(ID, &f.params(towns.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    towns["selectable"] = json!(false);
    towns["refreshRate"] = json!(30);
    towns["renderer"]["symbol"]["minScale"] = json!(20);
    towns["vendorExtension"] = json!(false);
    let out = s.run(ID, &f.params(towns)).unwrap();
    let notes = out["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 3);
    assert!(notes.iter().all(|n| n["text"] != "selectable"));
    for (property, code) in
        [("refreshRate", "dropped.arcgis-setting"), ("vendorExtension", "dropped.arcgis-setting"), ("minScale", "dropped.arcgis-symbol")]
    {
        assert!(notes.iter().any(|n| n["text"] == property && n["count"] == 1 && n["layer"] == "Towns" && n["loss"] == code), "{notes:?}");
    }
}

#[test]
fn arcgis_review_missing_file_geodatabase_has_a_specific_reason() {
    let f = Folder::new("missinggdb");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["featureTable"]["dataConnection"] = json!({"type":"CIMStandardDataConnection","workspaceFactory":"FileGDB",
        "workspaceConnectionString":"DATABASE=missing.gdb","dataset":"towns"});
    for missing in [true, false] {
        if !missing {
            std::fs::create_dir(f.0.join("missing.gdb")).unwrap();
        }
        let out = s.run(ID, &f.params(towns.clone())).unwrap();
        let notes = out["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0]["layer"], "Towns");
        assert_eq!(notes[0]["count"], 1);
        assert_eq!(notes[0]["loss"], "dropped.arcgis-layer");
        assert_eq!(notes[0]["text"].as_str().unwrap().contains("error.file-not-found"), missing, "{notes:?}");
        assert!(s.map().layer_by_name("Towns").is_some());
    }
}

#[test]
fn arcgis_review_colour_models_preserve_alpha() {
    let f = Folder::new("colour-models");
    for (kind, values, want) in [
        ("CIMHSVColor", json!([210, 50, 80, 50]), Rgba::new(102, 153, 204, 128)),
        ("CIMHSVColor", json!([360, 100, 100, 0]), Rgba::new(255, 0, 0, 0)),
        ("CIMCMYKColor", json!([0, 50, 100, 20, 40]), Rgba::new(204, 102, 0, 102)),
        ("CIMLABColor", json!([50, 0, 0, 50]), Rgba::new(119, 119, 119, 128)),
        ("CIMGrayColor", json!([167, 80]), Rgba::new(167, 167, 167, 204)),
        ("CIMRGBColor", json!([5, 15, 25]), Rgba::rgb(5, 15, 25)),
    ] {
        let mut towns = layer();
        let mut marker = symbol();
        marker["symbol"]["symbolLayers"][0]["markerGraphics"][0]["symbol"]["symbolLayers"][0]["color"] =
            json!({"type":kind,"values":values});
        towns["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":marker});
        let mut s = Session::new(Project::default());
        let out = s.run(ID, &f.params(towns)).unwrap();
        assert_eq!(s.map().layer_by_name("Towns").unwrap().renderer.base_symbol().fill, want, "{kind}");
        assert_eq!(out["notes"], json!([]), "{kind}");
    }
}

#[test]
fn arcgis_review_xml_class_keys_remain_text() {
    let f = Folder::new("xml-keys");
    let xml = r#"<CIMLayerDocument xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
    <LayerDefinitions><CIMFeatureLayer><URI>one</URI><Name>Towns</Name>
    <FeatureTable><DataConnection><WorkspaceConnectionString>DATABASE=.</WorkspaceConnectionString>
    <Dataset>towns.geojson</Dataset></DataConnection></FeatureTable>
    <Renderer xsi:type="CIMUniqueValueRenderer"><Fields><String>name</String></Fields>
    <Groups><CIMUniqueValueGroup><Classes><CIMUniqueValueClass>
    <Values><CIMUniqueValue><FieldValues><String>007</String></FieldValues></CIMUniqueValue></Values>
    <Symbol><Symbol xsi:type="CIMPolygonSymbol"><SymbolLayers><CIMSolidFill><Color xsi:type="CIMRGBColor">
    <Values><Double>1</Double><Double>2</Double><Double>3</Double></Values></Color></CIMSolidFill></SymbolLayers></Symbol></Symbol>
    </CIMUniqueValueClass></Classes></CIMUniqueValueGroup></Groups></Renderer>
    </CIMFeatureLayer></LayerDefinitions></CIMLayerDocument>"#;
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &json!({"text":xml,"dir":f.0})).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert!(matches!(&s.map().layer_by_name("Towns").unwrap().renderer,Renderer::Unique{classes,..} if classes[0].0=="007"));
}

#[test]
fn arcgis_review_wkid_alias_and_unknown_system_keep_layers() {
    let f = Folder::new("wkid");
    for id in [102100, 102113, 999999] {
        let mut s = Session::new(Project::default());
        let doc = json!({"type":"CIMMapDocument","mapDefinition":{"type":"CIMMap","name":"Places",
            "spatialReference":{"wkid":id},"layers":["CIMPATH=map/towns.json"]},"layerDefinitions":[layer()]});
        let out = s.run(ID, &json!({"text":doc.to_string(),"dir":f.0})).unwrap();
        assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
        assert_eq!(s.map().projection, rustgis_map::Projection::WebMercator);
        if id == 999999 {
            assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-setting");
            assert_eq!(out["notes"][0]["count"], 1);
            assert_eq!(out["notes"][0]["layer"], "Places");
        } else {
            assert_eq!(out["notes"], json!([]), "{id}");
        }
    }
}

#[test]
fn arcgis_review_notices_explain_counts_and_name_layers() {
    let f = Folder::new("plain-notices");
    let mut towns = layer();
    towns["popups"] = json!([{"type":"CIMPopupInfo"},{"type":"CIMPopupInfo"}]);
    let mut marker = symbol();
    marker["symbol"]["symbolLayers"][0]["markerGraphics"][0]["symbol"]["symbolLayers"][0]["color"] =
        json!({"type":"CIMLabColor","values":[45,1,2,80]});
    towns["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":marker});
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(towns)).unwrap();
    for (id, phrase) in [("dropped.arcgis-popup", "2 pop-ups"), ("approximated.arcgis-symbol", "1 symbol")] {
        let notices: Vec<_> = s.notices.iter().filter(|n| n.loss().is_some_and(|code| code.spec().id == id)).collect();
        assert_eq!(notices.len(), 1, "{out}");
        let text = &notices[0].text;
        assert!(text.contains("Towns") && text.contains(phrase) && !text.contains(id), "{text}");
    }
}

fn with_symbol(kind: &str, parts: Value) -> Value {
    let mut towns = layer();
    towns["renderer"] =
        json!({"type":"CIMSimpleRenderer","symbol":{"type":"CIMSymbolReference","symbol":{"type":kind,"symbolLayers":parts}}});
    towns
}

#[test]
fn arcgis_symbols_stacks_reverse_and_keep_class_ink() {
    let f = Folder::new("stack");
    let mut s = Session::new(Project::default());
    let ink = |r| json!({"type":"CIMRGBColor","values":[r,10,20,100]});
    let line = json!([{"type":"CIMSolidStroke","color":ink(220),"width":1.5,"effects":[{"type":"CIMGeometricEffectDashes","dashTemplate":[3,6]}]},
 {"type":"CIMSolidStroke","color":ink(50),"width":3}]);
    let poly = json!([{"type":"CIMSolidFill","color":ink(220)},{"type":"CIMSolidFill","color":ink(50)}]);
    let mut roads = with_symbol("CIMLineSymbol", line);
    let polygons = with_symbol("CIMPolygonSymbol", poly);
    let mismatch = s.run(ID, &f.params(polygons.clone())).unwrap();
    assert!(mismatch["notes"].as_array().unwrap().iter().any(|n| n["loss"] == "dropped.arcgis-symbol" && n["count"] == 2));
    let geometry = |value: Value| {
        let data = json!({"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Lima"},"geometry":value}]});
        std::fs::write(f.0.join("towns.geojson"), data.to_string()).unwrap();
    };
    let path = json!({"type":"LineString","coordinates":[[0,0],[1,1]]});
    for doc in [&roads, &polygons] {
        geometry(if doc == &roads { path.clone() } else { json!({"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}) });
        let out = s.run(ID, &f.params(doc.clone())).unwrap();
        assert_eq!(out["notes"], json!([]));
        let l = s.map().layer_by_name("Towns").unwrap();
        if doc == &roads {
            assert_eq!(l.line_strokes.len(), 2);
            assert_eq!(l.line_strokes[0].width, Some(4.));
            assert_eq!(l.line_strokes[1].dash.unwrap().steps(), &[4., 8.]);
        } else {
            assert_eq!(l.fill_layers.len(), 2);
            assert_eq!(l.fill_layers[0].color, Some(Rgba::rgb(50, 10, 20)));
        }
    }
    geometry(path);
    let symbol = roads["renderer"]["symbol"].clone();
    roads["renderer"] = json!({"type":"CIMUniqueValueRenderer","fields":["name"],"groups":[{"classes":[{"symbol":symbol,"values":[{"fieldValues":["Lima"]}]}]}]});
    assert_eq!(s.run(ID, &f.params(roads)).unwrap()["notes"], json!([]));
    let Renderer::Unique { class_strokes, .. } = &s.map().layer_by_name("Towns").unwrap().renderer else { panic!() };
    assert_eq!(class_strokes["Lima"].len(), 2);
}

#[test]
fn arcgis_symbols_marker_geometry_and_characters() {
    use rustgis_map::symbology::Marker;
    let f = Folder::new("shapes");
    let mut s = Session::new(Project::default());
    for (points, want) in [
        (json!([[0, 0], [0, 2], [2, 2], [2, 0], [0, 0]]), Marker::Square),
        (json!([[0, 1], [1, 2], [2, 1], [1, 0], [0, 1]]), Marker::Diamond),
        (json!([[0, 0], [1, 2], [2, 0], [0, 0]]), Marker::Triangle),
    ] {
        let mut parts = symbol()["symbol"]["symbolLayers"].clone();
        parts[0]["markerGraphics"][0]["geometry"] = json!({"rings":[points]});
        let out = s.run(ID, &f.params(with_symbol("CIMPointSymbol", parts))).unwrap();
        assert_eq!(s.map().layer_by_name("Towns").unwrap().renderer.base_symbol().marker, want);
        assert_eq!(out["notes"], json!([]));
    }
    let inner = symbol()["symbol"]["symbolLayers"][0]["markerGraphics"][0]["symbol"].clone();
    let parts = json!([{"type":"CIMCharacterMarker","size":9,"characterIndex":65,"symbol":inner}]);
    let out = s.run(ID, &f.params(with_symbol("CIMPointSymbol", parts))).unwrap();
    assert!(matches!(s.map().layer_by_name("Towns").unwrap().renderer.base_symbol().marker,Marker::Char(g) if g.ch=='A'));
    assert_eq!(out["notes"], json!([]));
}

#[test]
fn arcgis_symbols_geometry_is_never_silently_clipped() {
    let f = Folder::new("shape-bounds");
    let mut s = Session::new(Project::default());
    for (geometry, n) in [(json!({"points":vec![json!([1,2]);1007]}), 1007), (json!({"paths":[vec![json!([1,2]);20013]]}), 20012)] {
        let mut parts = symbol()["symbol"]["symbolLayers"].clone();
        parts[0]["markerGraphics"][0]["geometry"] = geometry;
        let out = s.run(ID, &f.params(with_symbol("CIMPointSymbol", parts))).unwrap();
        assert!(
            out["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["loss"] == "dropped.arcgis-symbol" && v["count"] == n && v["layer"] == "Towns"),
            "{out}"
        );
    }
}

#[test]
fn arcgis_symbols_embedded_picture_and_refused_url() {
    use rustgis_map::symbology::Marker;
    let f = Folder::new("picture");
    let mut s = Session::new(Project::default());
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
    let data = base64::engine::general_purpose::STANDARD.encode(svg);
    for (url, good) in [
        (format!("data:image/svg+xml;base64,{data}"), true),
        ("https://example.invalid/x.png".into(), false),
        ("data:image/png;base64,AA==".into(), false),
    ] {
        let parts = json!([{"type":"CIMPictureMarker","size":12,"url":url}]);
        let out = s.run(ID, &f.params(with_symbol("CIMPointSymbol", parts))).unwrap();
        if good {
            let sym = s.map().layer_by_name("Towns").unwrap().renderer.base_symbol();
            assert!(matches!(sym.marker,Marker::Picture(p) if p.base64()==data));
            assert_eq!(sym.size, 32.);
            assert_eq!(out["notes"], json!([]));
        } else {
            assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-symbol");
            assert_eq!(out["notes"][0]["count"], 1);
        }
    }
}

#[test]
fn arcgis_labels_list_keeps_each_text_style_and_position() {
    use rustgis_map::symbology::LabelPlacement;
    let f = Folder::new("labels");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["labelVisibility"] = json!(true);
    let ink = |red| json!({"type":"CIMPolygonSymbol","symbolLayers":[{"type":"CIMSolidFill","color":{"type":"CIMRGBColor","values":[red,2,3,100]}}]});
    towns["labelClasses"] = json!([
        {"type":"CIMLabelClass","name":"Cities","visibility":true,"expression":"$feature.name","expressionEngine":"Arcade",
        "whereClause":"n > 1","maplexLabelPlacementProperties":{"type":"CIMMaplexLabelPlacementProperties","pointPlacementMethod":"NorthEastOfPoint"},
        "textSymbol":{"type":"CIMSymbolReference","symbol":{"type":"CIMTextSymbol","height":12,"fontStyleName":"Bold Italic",
            "symbol":ink(77),"haloSymbol":ink(255),"haloSize":1.5}}},
        {"type":"CIMLabelClass","name":"Other","visibility":false,"expression":"$feature.name + ' ' + $feature.n",
        "standardLabelPlacementProperties":{"type":"CIMStandardLabelPlacementProperties","pointPlacementMethod":"OnTopPoint"},
        "textSymbol":{"type":"CIMTextSymbol","height":8,"symbol":ink(33)}}
    ]);
    let out = s.run(ID, &f.params(towns)).unwrap();
    assert_eq!(out["notes"], json!([]));
    let l = s.map().layer_by_name("Towns").unwrap();
    let labels = &l.labels;
    assert!(labels.enabled);
    let a = labels.class("Cities").unwrap();
    assert!(a.visible && a.bold && a.italic && a.halo);
    assert_eq!((a.field.as_str(), a.size, a.placement), ("name", 12., LabelPlacement::AboveRight));
    assert_eq!(a.color, Rgba::rgb(77, 2, 3));
    assert_eq!(a.halo_color, Some(Rgba::rgb(255, 2, 3)));
    assert_eq!(a.halo_width, Some(1.5));
    assert_eq!(a.where_.as_deref(), Some("n > 1"));
    let b = labels.class("Other").unwrap();
    assert!(!b.visible && !b.halo && !b.bold);
    assert_eq!((b.size, b.placement, b.color), (8., LabelPlacement::Center, Rgba::rgb(33, 2, 3)));
    let e = rustgis_data::query::parse(b.by.text.as_deref().unwrap(), &l.dataset).unwrap();
    assert_eq!(rustgis_data::query::value(&e, &l.dataset, 0, &Default::default()).to_string(), "Lima 7");
    assert!(s.undo());
}

#[test]
fn arcgis_labels_unsupported_rule_is_hidden_and_counted() {
    let f = Folder::new("label-loss");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["labelVisibility"] = json!(true);
    towns["labelClasses"] = json!([
        {"type":"CIMLabelClass","name":"Script","visibility":true,"expression":"Upper($feature.name)"},
        {"type":"CIMLabelClass","name":"Large","visibility":true,"expression":"[name]","expressionEngine":"Python",
         "textSymbol":{"type":"CIMTextSymbol","height":1234}},
        {"type":"CIMLabelClass","name":"Filtered","visibility":true,"expression":"$feature.name","whereClause":"unsupported_function(n)"}
    ]);
    let out = s.run(ID, &f.params(towns)).unwrap();
    let labels = &s.map().layer_by_name("Towns").unwrap().labels;
    assert!(!labels.class("Script").unwrap().visible);
    assert!(!labels.class("Filtered").unwrap().visible);
    assert_eq!(labels.class("Large").unwrap().size, 72.);
    let notes = out["notes"].as_array().unwrap();
    for (code, n) in [("dropped.arcgis-expression", 2), ("approximated.arcgis-label", 1)] {
        assert_eq!(
            notes.iter().filter(|v| v["loss"] == code && v["layer"] == "Towns").map(|v| v["count"].as_u64().unwrap()).sum::<u64>(),
            n,
            "{out}"
        );
    }
}

#[test]
fn arcgis_labels_count_every_class_over_the_limit() {
    let f = Folder::new("label-limit");
    let mut s = Session::new(Project::default());
    let mut towns = layer();
    towns["labelClasses"] = json!(
        (0..69)
            .map(|i| json!({"type":"CIMLabelClass","name":format!("Rule {i}"),"visibility":true,"expression":"$feature.name"}))
            .collect::<Vec<_>>()
    );
    let out = s.run(ID, &f.params(towns)).unwrap();
    let labels = &s.map().layer_by_name("Towns").unwrap().labels;
    assert_eq!(labels.in_order().count(), 64);
    assert!(!labels.enabled);
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-label");
    assert_eq!(out["notes"][0]["count"], 5);
}

fn grid(name: &str) -> Folder {
    let f = Folder::new(name);
    std::fs::write(f.0.join("dem.asc"), "ncols 2\nnrows 2\nxllcorner 0\nyllcorner 0\ncellsize 1\n-1 0\n1 2\n").unwrap();
    std::fs::write(f.0.join("dem.prj"),r#"GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433],AUTHORITY["EPSG","4326"]]"#).unwrap();
    f
}
fn dem(colorizer: Value) -> Value {
    json!({"type":"CIMRasterLayer","uRI":"CIMPATH=map/towns.json","name":"Height","dataConnection":{"type":"CIMStandardDataConnection","workspaceFactory":"Raster","workspaceConnectionString":"DATABASE=.","dataset":"dem.asc"},"colorizer":colorizer})
}
fn red_cell() -> Value {
    json!({"type":"CIMRGBColor","values":[255,0,0,100]})
}

#[test]
fn arcgis_raster_zero_break_and_exclusions() {
    use rustgis_map::raster::RasterRenderer;
    let f = grid("cells");
    let mut s = Session::new(Project::default());
    let out=s.run(ID,&f.params(dem(json!({"type":"CIMRasterClassifyColorizer","minimumBreak":-1,"colorRamp":{"type":"CIMRandomHSVColorRamp"},"heading":"Class","exclusionValues":[2,1],
 "classBreaks":[{"type":"CIMRasterClassBreak","color":red_cell(),"label":"low"},{"upperBound":3,"color":{"type":"CIMGrayColor","values":[100,100]}}]})))).unwrap();
    assert_eq!(out["notes"], json!([]));
    let r = s.map().layer_by_name("Height").unwrap().raster.as_ref().unwrap();
    let paint = rustgis_map::raster::Colorizer::new(&r.style, r.drawing_grid().unwrap(), None);
    assert_eq!(paint.color(&[0.], None), Some([255, 0, 0, 255]));
    assert_eq!(paint.color(&[1.], None), None);
    let RasterRenderer::Classify { breaks, class_colors, class_labels, .. } = &r.style.renderer else { panic!() };
    assert_eq!(breaks, &[0., 3.]);
    assert_eq!(class_colors[&0], Rgba::rgb(255, 0, 0));
    assert_eq!(class_labels[&0], "low");
    assert_eq!((r.style.mask.min, r.style.mask.max), (Some(-1.), Some(3.)));
    assert_eq!(r.style.mask.values, [1., 2.]);
}

#[test]
fn arcgis_raster_unique_stretch_and_rgb() {
    use rustgis_map::raster::{RasterRenderer, Resampling, Stretch};
    let f = grid("bands");
    for (i,v) in [
 json!({"type":"CIMRasterUniqueValueColorizer","fieldName":"Value","groups":[{"classes":[{"color":red_cell(),"values":[2,0],"label":"red"}]}]}),
 json!({"type":"CIMRasterStretchColorizer","stretchType":"Custom","customStretchMax":9,"invert":true,"resamplingType":"BilinearInterpolation"}),
 json!({"type":"CIMRasterRGBColorizer","redBandIndex":0,"greenBandIndex":0,"blueBandIndex":0,"stretchType":"None"})
 ].into_iter().enumerate(){
 let mut s=Session::new(Project::default());
 let out=s.run(ID,&f.params(dem(v))).unwrap();
 assert_eq!(out["notes"],json!([]));
 let style=&s.map().layer_by_name("Height").unwrap().raster.as_ref().unwrap().style;
 match (&style.renderer,i){
 (RasterRenderer::UniqueValues{values,class_labels,..},0)=>{assert_eq!(values,&[(0.,Rgba::rgb(255,0,0)),(2.,Rgba::rgb(255,0,0))]);assert_eq!(class_labels["0"],"red")},
 (RasterRenderer::Stretch{invert:true,..},1)=>{assert_eq!(style.stretch,Stretch::custom(0.,9.));assert_eq!(style.resampling,Resampling::Bilinear)},
 (RasterRenderer::Rgb{red:0,green:0,blue:0},2)=>{},
 _=>panic!()
 }
 }
}

#[test]
fn arcgis_raster_losses_and_missing_file() {
    let f = grid("grid-loss");
    for (colorizer, code, count) in [
        (json!({"type":"CIMRasterColorMapColorizer"}), "dropped.arcgis-setting", 1),
        (json!({"type":"CIMRasterRGBColorizer","redBandIndex":3}), "dropped.arcgis-setting", 1),
        (json!({"type":"CIMRasterStretchColorizer","stretchType":"Logarithm","sharpening":2}), "dropped.arcgis-setting", 2),
        (
            json!({"type":"CIMRasterClassifyColorizer","classBreaks":[{"upperBound":7,"color":red_cell()}],"exclusionRanges":[{},{}]}),
            "dropped.arcgis-setting",
            2,
        ),
        (
            json!({"type":"CIMRasterUniqueValueColorizer","groups":[{"classes":[{"values":(0..259).collect::<Vec<_>>(),"color":red_cell()}]}]}),
            "dropped.arcgis-setting",
            3,
        ),
    ] {
        let mut s = Session::new(Project::default());
        let out = s.run(ID, &f.params(dem(colorizer))).unwrap();
        let raster = s.map().layer_by_name("Height").unwrap().raster.as_ref().unwrap();
        assert!(!matches!(raster.style.renderer, rustgis_map::raster::RasterRenderer::Colormap { .. }));
        let notes = out["notes"].as_array().unwrap();
        assert!(notes.iter().all(|n| n["loss"] == code && n["layer"] == "Height"), "{notes:?}");
        assert_eq!(notes.iter().map(|n| n["count"].as_u64().unwrap()).sum::<u64>(), count, "{notes:?}");
    }
    let mut s = Session::new(Project::default());
    let mut m = dem(json!({"type":"CIMRasterStretchColorizer"}));
    m["uRI"] = json!("missing");
    m["dataConnection"]["dataset"] = json!("missing.tif");
    let input = json!({"type":"CIMLayerDocument","layers":["missing","CIMPATH=map/towns.json"],"layerDefinitions":[m,layer()]});
    let out = s.run(ID, &json!({"dir":f.0,"text":input.to_string()})).unwrap();
    assert_eq!(s.map().layers.len(), 1);
    assert!(s.map().layer_by_name("Towns").is_some());
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-layer");
    assert_eq!(out["notes"][0]["layer"], "Height");
    assert_eq!(out["notes"][0]["count"], 1);
}
#[test]
fn arcgis_labels_use_loaded_geometry_for_maplex_methods() {
    use rustgis_map::symbology::LabelPlacement;
    let f = Folder::new("placement");
    for (kind, coords, want) in [
        ("LineString", json!([[0, 0], [2, 2]]), LabelPlacement::Parallel),
        ("Polygon", json!([[[0, 0], [2, 0], [2, 2], [0, 0]]]), LabelPlacement::Center),
    ] {
        let data = json!({"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Park"},
            "geometry":{"type":kind,"coordinates":coords}}]});
        std::fs::write(f.0.join("towns.geojson"), data.to_string()).unwrap();
        for unsupported in [false, true] {
            let mut s = Session::new(Project::default());
            let mut v = layer();
            let mut props = json!({"type":"CIMMaplexLabelPlacementProperties","pointPlacementMethod":"AroundPoint",
                "linePlacementMethod":"CenteredStraightOnLine","polygonPlacementMethod":"HorizontalInPolygon"});
            let key = if kind == "Polygon" { "polygonPlacementMethod" } else { "linePlacementMethod" };
            if unsupported {
                props[key] = json!("Unsupported");
            }
            v["labelVisibility"] = json!(true);
            v["labelClasses"] = json!([{"type":"CIMLabelClass","name":"Main","expression":"$feature.name","visibility":true,
                "maplexLabelPlacementProperties":props}]);
            let out = s.run(ID, &f.params(v)).unwrap();
            let label = &s.map().layer_by_name("Towns").unwrap().labels.default;
            assert!(!label.other_positions, "{kind}");
            if unsupported {
                let notes = out["notes"].as_array().unwrap();
                assert_eq!(notes.len(), 1, "{out}");
                assert_eq!(notes[0]["text"], key);
                assert_eq!(notes[0]["layer"], "Towns");
                assert_eq!(notes[0]["loss"], "dropped.arcgis-label");
                assert_eq!(notes[0]["count"], 1);
            } else {
                assert_eq!(label.placement, want, "{kind}");
                assert_eq!(out["notes"], json!([]));
            }
        }
    }
}

#[test]
fn arcgis_symbols_hatch_keeps_the_angle_spacing_colour_and_phase() {
    use rustgis_map::fills::FillPattern;
    let f = Folder::new("hatching");
    std::fs::write(f.0.join("towns.geojson"), r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}}]}"#).unwrap();
    let mut s = Session::new(Project::default());
    let hatch = json!({"type":"CIMHatchFill","separation":6,"rotation":90,"offsetX":1.5,"offsetY":0,
        "lineSymbol":{"type":"CIMLineSymbol","symbolLayers":[{"type":"CIMSolidStroke","width":1.5,
        "color":{"type":"CIMRGBColor","values":[80,20,40,100]}}]}});
    let mut doc = with_symbol("CIMPolygonSymbol", json!([hatch]));
    let out = s.run(ID, &f.params(doc.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    let layers = &s.map().layer_by_name("Towns").unwrap().fill_layers;
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].color, Some(Rgba::rgb(80, 20, 40)));
    assert_eq!(layers[0].pattern, FillPattern::Hatch { angle: 90., spacing: 8., width: 2., offset: 2. });
    doc["renderer"]["symbol"]["symbol"]["symbolLayers"][0]["separation"] = json!(99999);
    let out = s.run(ID, &f.params(doc)).unwrap();
    assert_eq!(out["notes"][0]["loss"], "approximated.arcgis-symbol");
    assert_eq!(out["notes"][0]["count"], 1);
}

#[test]
fn arcgis_symbols_offset_preserves_the_side_and_skips_zero() {
    let f = Folder::new("offset");
    std::fs::write(f.0.join("towns.geojson"), r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[0,0],[1,1]]}}]}"#).unwrap();
    let mut s = Session::new(Project::default());
    for amount in [0., 3., -3., 150.] {
        let doc = with_symbol(
            "CIMLineSymbol",
            json!([{"type":"CIMSolidStroke","width":1.5,
            "color":{"type":"CIMRGBColor","values":[10,20,30,100]},
            "effects":[{"type":"CIMGeometricEffectOffset","method":"Mitered","option":"Fast","offset":amount}]}]),
        );
        let out = s.run(ID, &f.params(doc)).unwrap();
        let strokes = &s.map().layer_by_name("Towns").unwrap().line_strokes;
        if amount == 150. {
            assert_eq!(out["notes"][0]["loss"], "approximated.arcgis-symbol");
            assert_eq!(out["notes"][0]["count"], 1);
            assert_eq!(strokes[0].offset, -100.);
        } else {
            assert_eq!(out["notes"], json!([]));
            if amount == 0. {
                assert!(strokes.is_empty());
            } else {
                assert_eq!(strokes[0].offset, -amount as f32 * 4. / 3.);
            }
        }
    }
}

#[test]
fn arcgis_labels_no_halo_ink_means_no_halo_or_colour_loss() {
    let f = Folder::new("halo-size");
    let mut v = layer();
    v["labelVisibility"] = json!(true);
    v["labelClasses"] = json!([{"type":"CIMLabelClass","name":"Main","visibility":true,"expression":"[name]",
        "textSymbol":{"type":"CIMTextSymbol","haloSize":1}}]);
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(v)).unwrap();
    assert!(!s.map().layer_by_name("Towns").unwrap().labels.default.halo);
    assert_eq!(out["notes"], json!([]));
}

#[test]
fn arcgis_labels_only_the_maps_engine_controls_placement() {
    use rustgis_map::symbology::LabelPlacement;
    let f = Folder::new("engine-choice");
    for (engine, expected) in
        [("CIMStandardGeneralPlacementProperties", LabelPlacement::Center), ("CIMMaplexGeneralPlacementProperties", LabelPlacement::Above)]
    {
        let mut v = layer();
        v["labelVisibility"] = json!(true);
        v["labelClasses"] = json!([{"type":"CIMLabelClass","name":"Main","visibility":true,"expression":"[name]",
          "standardLabelPlacementProperties":{"type":"CIMStandardLabelPlacementProperties","pointPlacementMethod":"OnTopPoint"},
          "maplexLabelPlacementProperties":{"type":"CIMMaplexLabelPlacementProperties","pointPlacementMethod":"NorthOfPoint",
             "linePlacementMethod":"Unknown","canReduceFontSize":false,"fontHeightReductionStep":3}}]);
        let doc = json!({"type":"CIMMapDocument","mapDefinition":{"type":"CIMMap","name":"Labels","layers":["CIMPATH=map/towns.json"],
            "generalPlacementProperties":{"type":engine,"drawUnplacedLabels":false}},"layerDefinitions":[v]});
        let mut s = Session::new(Project::default());
        let out = s.run(ID, &json!({"text":doc.to_string(),"dir":f.0})).unwrap();
        assert_eq!(s.map().layer_by_name("Towns").unwrap().labels.default.placement, expected);
        assert_eq!(out["notes"], json!([]));
    }
}

#[test]
fn arcgis_raster_filegdb_routes_named_dataset_to_add_data() {
    let f = Folder::new("raster-gdb");
    let mut m = dem(json!({"type":"CIMRasterStretchColorizer"}));
    m["uRI"] = json!("missing");
    m["dataConnection"] = json!({"type":"CIMStandardDataConnection","workspaceFactory":"FileGDB","workspaceConnectionString":"DATABASE=missing.gdb","dataset":"DEM","datasetType":"esriDTRasterDataset"});
    let input = json!({"type":"CIMLayerDocument","layers":["missing","CIMPATH=map/towns.json"],"layerDefinitions":[m,layer()]});
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &json!({"dir":f.0,"text":input.to_string()})).unwrap();
    assert_eq!(s.map().layers.len(), 1);
    assert_eq!(out["notes"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-layer");
    assert!(out["notes"][0]["text"].as_str().unwrap().contains("error.file-not-found"), "{out}");
}

fn stylx(f: &Folder, names: &[&str], tail: usize) -> std::path::PathBuf {
    let path = f.0.join("lines.stylx");
    let mut db = rusqlite::Connection::open(&path).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute_batch("CREATE TABLE ITEMS (NAME TEXT, CLASS INTEGER, CONTENT BLOB)").unwrap();
    for (i, name) in names.iter().enumerate() {
        let symbol = json!({"type":"CIMLineSymbol","symbolLayers":[{"type":"CIMSolidStroke","width":1.5,"color":{"type":"CIMRGBColor","values":[10+i,20,30,100]}}]});
        tx.execute("INSERT INTO ITEMS VALUES (?,4,?)", rusqlite::params![name, symbol.to_string().into_bytes()]).unwrap();
    }
    for _ in 0..tail {
        tx.execute("INSERT INTO ITEMS VALUES ('legend',12,NULL)", []).unwrap();
    }
    tx.commit().unwrap();
    path
}

fn lines(f: &Folder) -> Session {
    std::fs::write(f.0.join("towns.geojson"),r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[0,0],[1,1]]}}]}"#).unwrap();
    let mut s = Session::new(Project::default());
    s.run(ID, &f.params(layer())).unwrap();
    s
}

#[test]
fn arcgis_style_selects_original_name_before_shortening() {
    let f = Folder::new("style-long");
    let prefix = "山".repeat(200);
    let wanted = format!("{prefix}B");
    let path = stylx(&f, &[&format!("{prefix}A"), &wanted], 0);
    let mut s = lines(&f);
    let out = s.run("style.importArcgis", &json!({"layer":"Towns","path":path,"from":wanted})).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(s.map().layer_by_name("Towns").unwrap().renderer.base_symbol().stroke, Rgba::rgb(11, 20, 30));
    assert!(s.undo());
    let err = s.run("style.importArcgis", &json!({"layer":"Towns","path":path,"from":prefix})).unwrap_err();
    assert!(err.contains("not found"), "{err}");
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["added"], 2);
    assert!(s.project.styles.iter().any(|x| x.name == prefix));
    assert_eq!(out["notes"].as_array().unwrap().iter().map(|n| n["count"].as_u64().unwrap()).sum::<u64>(), 3, "{out}");
}

#[test]
fn arcgis_style_reports_exhausted_scan_and_skipped_rows() {
    let f = Folder::new("style-cap");
    let path = stylx(&f, &["Creek"], 2049);
    let mut s = lines(&f);
    let err = s.run("style.importArcgis", &json!({"layer":"Towns","path":path,"from":"Lake"})).unwrap_err();
    assert!(err.contains("incomplete") && err.contains("2 rows"), "{err}");
    for (command, expected) in [("style.importArcgis", 2), ("style.addArcgis", 2049)] {
        let out = s.run(command, &json!({"layer":"Towns","path":path})).unwrap();
        let notes = out["notes"].as_array().unwrap();
        assert!(notes.iter().all(|n| n["loss"] == "dropped.arcgis-symbol"), "{out}");
        assert_eq!(notes.iter().map(|n| n["count"].as_u64().unwrap()).sum::<u64>(), expected, "{out}");
    }
}

#[test]
fn arcgis_style_add_bytes_undo_and_drop() {
    let f = Folder::new("style-clean");
    let path = stylx(&f, &["Creek"], 0);
    let data = base64::engine::general_purpose::STANDARD.encode(std::fs::read(path).unwrap());
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"data":data})).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(out["added"], 1);
    assert_eq!(s.project.styles.last().unwrap().name, "Creek");
    assert!(s.undo());
    assert!(s.project.styles.is_empty());
    assert_eq!(crate::project::open_command("Symbols.STYLX"), "style.addArcgis");
}

#[test]
fn arcgis_style_linear_ramp_and_unknown_item() {
    let f = Folder::new("style-ramp");
    let path = stylx(&f, &[], 1);
    let db = rusqlite::Connection::open(&path).unwrap();
    let ramp = json!({"type":"CIMLinearContinuousColorRamp","fromColor":red_cell(),"toColor":{"type":"CIMGrayColor","values":[0,100]}});
    db.execute("INSERT INTO ITEMS VALUES ('Heat',2,?)", [ramp.to_string()]).unwrap();
    drop(db);
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["ramps"], 1);
    assert_eq!(out["notes"].as_array().unwrap().len(), 1);
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-symbol");
    assert_eq!(s.project.ramps.last().unwrap().stops(), &[(0., Rgba::rgb(255, 0, 0)), (1., Rgba::rgb(0, 0, 0))]);
}

#[test]
fn arcgis_style_accepts_one_text_terminator_without_hiding_trailing_data() {
    let f = Folder::new("style-terminator");
    let path = stylx(&f, &["Road", "Corrupt"], 0);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE ITEMS SET CONTENT=CONTENT || char(0); UPDATE ITEMS SET CONTENT=CONTENT || 'more' WHERE NAME='Corrupt';")
        .unwrap();
    drop(db);
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["added"], 1);
    assert_eq!(s.project.styles.last().unwrap().name, "Road");
    assert_eq!(out["notes"].as_array().unwrap().len(), 1);
    assert_eq!(out["notes"][0]["layer"], "Corrupt");
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-symbol");
}

#[test]
fn arcgis_marker_defaults_are_scoped_to_their_symbol() {
    let f = Folder::new("marker-defaults");
    let mut s = Session::new(Project::default());
    let inner = symbol()["symbol"]["symbolLayers"][0]["markerGraphics"][0]["symbol"].clone();
    let parts = json!([{"type":"CIMCharacterMarker","size":9,"characterIndex":65,"symbol":inner,
        "fontType":"Unspecified","respectFrame":true,"scaleSymbolsProportionally":true,
        "anchorPoint":{"x":0,"y":0},"anchorPointUnits":"Relative","scaleX":1}]);
    let mut towns = with_symbol("CIMPointSymbol", parts);
    let point = &mut towns["renderer"]["symbol"]["symbol"];
    point["haloSize"] = json!(1);
    point["scaleX"] = json!(1);
    point["angleAlignment"] = json!("Display");
    let out = s.run(ID, &f.params(towns.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    let point = &mut towns["renderer"]["symbol"]["symbol"];
    point["haloSymbol"] = symbol();
    point["scaleX"] = json!(2);
    point["angleAlignment"] = json!("Map");
    let marker = &mut point["symbolLayers"][0];
    marker["anchorPoint"]["x"] = json!(1);
    marker["fontType"] = json!("TrueType");
    marker["respectFrame"] = json!(false);
    marker["scaleSymbolsProportionally"] = json!(false);
    marker["haloSize"] = json!(1);
    let out = s.run(ID, &f.params(towns)).unwrap();
    let notes = out["notes"].as_array().unwrap();
    for key in [
        "scaleX",
        "angleAlignment",
        "fontType",
        "anchorPoint",
        "anchorPointUnits",
        "respectFrame",
        "scaleSymbolsProportionally",
        "haloSize",
    ] {
        assert_eq!(
            notes
                .iter()
                .filter(|n| n["loss"] == "dropped.arcgis-setting" && n["text"] == key)
                .map(|n| n["count"].as_u64().unwrap())
                .sum::<u64>(),
            if key == "haloSize" { 2 } else { 1 },
            "{notes:?}"
        );
    }
}

#[test]
fn arcgis_dash_endings_and_miter_limit_only_skip_matching_defaults() {
    let f = Folder::new("dash-defaults");
    let mut s = Session::new(Project::default());
    let mut parts = json!([{"type":"CIMSolidStroke","color":{"type":"CIMRGBColor","values":[10,20,30,100]},
        "width":2,"joinStyle":"Round","miterLimit":10,"effects":[{"type":"CIMGeometricEffectDashes",
        "dashTemplate":[3,6],"lineDashEnding":"NoConstraint","controlPointEnding":"NoConstraint"}]}]);
    let out = s.run(ID, &f.params(with_symbol("CIMLineSymbol", parts.clone()))).unwrap();
    assert_eq!(out["notes"], json!([]));
    parts[0]["miterLimit"] = json!(9);
    for key in ["lineDashEnding", "controlPointEnding"] {
        parts[0]["effects"][0][key] = json!("HalfPattern");
    }
    let out = s.run(ID, &f.params(with_symbol("CIMLineSymbol", parts.clone()))).unwrap();
    let notes = out["notes"].as_array().unwrap();
    for key in ["miterLimit", "lineDashEnding", "controlPointEnding"] {
        assert!(notes.iter().any(|n| n["loss"] == "dropped.arcgis-setting" && n["text"] == key), "{notes:?}");
    }
    parts[0]["joinStyle"] = json!("Miter");
    parts[0]["miterLimit"] = json!(10);
    let out = s.run(ID, &f.params(with_symbol("CIMLineSymbol", parts))).unwrap();
    assert!(out["notes"].as_array().unwrap().iter().any(|n| n["text"] == "miterLimit"));
}

#[test]
fn arcgis_fields_alias_hidden_and_format() {
    let f = Folder::new("fields");
    let mut s = Session::new(Project::default());
    let mut l = layer();
    l["featureTable"]["fieldDescriptions"] =
        json!([{"type":"CIMFieldDescription","fieldName":"name","alias":"Place","visible":true},{"fieldName":"n","alias":"n"}]);
    let out = s.run(ID, &f.params(l.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    let d = &s.map().layer_by_name("Towns").unwrap().dataset;
    assert_eq!(d.fields[d.field_index("name").unwrap()].alias.as_deref(), Some("Place"));
    l["featureTable"]["fieldDescriptions"] = json!([{"fieldName":"n","visible":false,"numberFormat":{"type":"CIMNumericFormat","roundingValue":2}},{"fieldName":"name","visible":false}]);
    let out = s.run(ID, &f.params(l)).unwrap();
    let notes = out["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2, "{out}");
    assert!(notes.iter().all(|n| n["layer"] == "Towns" && n["loss"] == "dropped.arcgis-setting"));
    assert!(notes.iter().any(|n| n["text"] == "hidden field" && n["count"] == 2));
}

#[test]
fn arcgis_unused_settings_and_omitted_layers() {
    let f = Folder::new("omissions");
    let mut l = layer();
    l["scaleSymbols"] = json!(true);
    l["selectable"] = json!(false);
    l["featureTable"]["studyAreaSpatialRel"] = json!("Intersects");
    let mut doc = json!({"type":"CIMMapDocument","mapDefinition":{"type":"CIMMap","name":"Site","timeDisplay":{"type":"CIMMapTimeDisplay","timeValue":{"type":"TimeExtent","empty":false}},"spatialReference":{"wkid":4326,"WKT":"WGS84","XOrigin":-180,"XYTolerance":0.01,"HighPrecision":true},"layers":["CIMPATH=map/towns.json","base","anno"]},"layerDefinitions":[l,{"type":"CIMTiledServiceLayer","name":"Base","uRI":"base"},{"type":"CIMAnnotationLayer","name":"Street names","uRI":"anno"}]});
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &json!({"dir":f.0,"text":doc.to_string()})).unwrap();
    let notes = out["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2, "{out}");
    for name in ["Base", "Street names"] {
        assert!(notes.iter().any(|n| n["layer"] == name && n["loss"] == "dropped.arcgis-layer"));
    }
    doc["mapDefinition"]["timeDisplay"]["timeValue"]["startTime"] = json!("2026-01-01");
    let out = s.run(ID, &json!({"dir":f.0,"text":doc.to_string()})).unwrap();
    assert!(out["notes"].as_array().unwrap().iter().any(|n| n["text"] == "CIMMapTimeDisplay" && n["loss"] == "dropped.arcgis-setting"));
}

#[test]
fn arcgis_lab_gamut_clipping_is_counted() {
    let f = Folder::new("lab");
    let mut l = layer();
    let mut m = symbol();
    m["symbol"]["symbolLayers"][0]["markerGraphics"][0]["symbol"]["symbolLayers"][0]["color"] =
        json!({"type":"CIMLABColor","values":[60,120,120,100]});
    l["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":m});
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(l)).unwrap();
    assert_eq!(out["notes"][0]["loss"], "approximated.arcgis-symbol");
    assert_eq!(s.map().layer_by_name("Towns").unwrap().renderer.base_symbol().fill, Rgba::rgb(255, 0, 0));
}

#[test]
fn arcgis_disabled_labels_retain_classes_and_report_failed_rules() {
    let f = Folder::new("disabled");
    let mut l = layer();
    l["labelVisibility"] = json!(false);
    l["labelClasses"] = json!([{"type":"CIMLabelClass","name":"Main","visibility":true,"expression":"$feature.name","newSetting":42,
 "maplexLabelPlacementProperties":{"type":"CIMMaplexLabelPlacementProperties","pointPlacementMethod":"NorthOfPoint"}},
 {"type":"CIMLabelClass","name":"Other","visibility":true,"expression":"[n]"}]);
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(l.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    let labels = &s.map().layer_by_name("Towns").unwrap().labels;
    assert!(!labels.enabled);
    assert_eq!(labels.default.field, "n");
    assert_eq!(labels.classes[0].field, "name");
    assert_eq!(labels.classes[0].placement, rustgis_map::symbology::LabelPlacement::Above);
    l["labelClasses"][1]["expression"] = json!("Bad()");
    l["labelClasses"][1]["whereClause"] = json!("Unsupported()");
    let out = s.run(ID, &f.params(l)).unwrap();
    let notes = out["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2, "{out}");
    assert!(notes.iter().all(|n| n["loss"] == "dropped.arcgis-expression"));
}

#[test]
fn arcgis_maplex_defaults_and_active_rotation() {
    let f = Folder::new("defaults");
    let mut l = layer();
    l["labelVisibility"] = json!(true);
    l["labelClasses"] = json!([{"type":"CIMLabelClass","name":"Main","visibility":true,"expression":"[name]",
 "maplexLabelPlacementProperties":{"type":"CIMMaplexLabelPlacementProperties","rotationProperties":{"type":"CIMMaplexRotationProperties","enable":false},
 "strategyPriorities":{"type":"CIMMaplexStrategyPriorities","stacking":1,"overrun":2,"fontCompression":3,"fontReduction":4,"abbreviation":5},
 "offsetAlongLineProperties":{"type":"CIMMaplexOffsetAlongLineProperties","placementMethod":"BestPositionAlongLine","distance":0,"tolerance":0}}}]);
    let mut s = Session::new(Project::default());
    let out = s.run(ID, &f.params(l.clone())).unwrap();
    assert_eq!(out["notes"], json!([]));
    l["labelClasses"][0]["maplexLabelPlacementProperties"]["rotationProperties"]["enable"] = json!(true);
    let out = s.run(ID, &f.params(l)).unwrap();
    assert_eq!(out["notes"][0]["loss"], "dropped.arcgis-setting");
}

#[test]
fn arcgis_style_lab_ramps_report_rgb_interpolation() {
    let f = Folder::new("style-lab");
    let path = stylx(&f, &[], 0);
    let db = rusqlite::Connection::open(&path).unwrap();
    let ramp = json!({"type":"CIMLinearContinuousColorRamp","colorSpace":{"type":"CIMICCColorSpace","url":"CIELAB"},"fromColor":{"type":"CIMLABColor","values":[50,0,0,100]},"toColor":{"type":"CIMLABColor","values":[90,0,0,100]}});
    db.execute("INSERT INTO ITEMS VALUES ('Light',2,?)", [ramp.to_string()]).unwrap();
    drop(db);
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["ramps"], 1);
    assert_eq!(s.project.ramps[0].stops()[0].1, Rgba::rgb(119, 119, 119));
    assert_eq!(out["notes"].as_array().unwrap().len(), 1);
    assert_eq!(out["notes"][0]["loss"], "approximated.arcgis-symbol");
}

#[test]
fn arcgis_style_keeps_same_name_across_kinds() {
    let f = Folder::new("style-kinds");
    let path = stylx(&f, &["Green"], 0);
    let db = rusqlite::Connection::open(&path).unwrap();
    let fill = json!({"type":"CIMPolygonSymbol","symbolLayers":[{"type":"CIMSolidFill","color":red_cell()}]});
    db.execute("INSERT INTO ITEMS VALUES ('Green',5,?)", [fill.to_string()]).unwrap();
    drop(db);
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["added"], 2);
    assert_ne!(s.project.styles[0].name, s.project.styles[1].name);
    assert_eq!(out["notes"][0]["loss"], "approximated.arcgis-symbol");
}

#[test]
fn arcgis_style_bad_archives_leave_neighbours_intact() {
    let f = Folder::new("style-zip");
    let path = stylx(&f, &["Good"], 0);
    let db = rusqlite::Connection::open(&path).unwrap();
    let large = rustgis_data::zip::write(&[("item".to_string(), vec![0; cim::MAX_BYTES + 1])]).unwrap();
    for (name, data) in [("Broken", b"PKbroken".to_vec()), ("Large", large)] {
        db.execute("INSERT INTO ITEMS VALUES (?,4,?)", rusqlite::params![name, data]).unwrap();
    }
    db.execute("INSERT INTO ITEMS SELECT 'Last',CLASS,CONTENT FROM ITEMS WHERE NAME='Good'", []).unwrap();
    drop(db);
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["added"], 2);
    let notes = out["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().all(|n| n["loss"] == "dropped.arcgis-symbol"));
}

#[test]
fn arcgis_style_multipart_keeps_colour_jump_at_boundary() {
    let f = Folder::new("style-jump");
    let path = stylx(&f, &[], 0);
    let db = rusqlite::Connection::open(&path).unwrap();
    let segment = |a, b| json!({"type":"CIMLinearContinuousColorRamp","fromColor":{"type":"CIMGrayColor","values":[a,100]},"toColor":{"type":"CIMGrayColor","values":[b,100]}});
    let ramp = json!({"type":"CIMMultipartColorRamp","weights":[1,1],"colorRamps":[segment(0,50),segment(150,200)]});
    db.execute("INSERT INTO ITEMS VALUES ('Jump',2,?)", [ramp.to_string()]).unwrap();
    drop(db);
    let mut s = Session::new(Project::default());
    let out = s.run("style.addArcgis", &json!({"path":path})).unwrap();
    assert_eq!(out["notes"], json!([]));
    assert_eq!(
        s.project.ramps[0].stops(),
        &[(0., Rgba::rgb(0, 0, 0)), (0.5, Rgba::rgb(50, 50, 50)), (0.5, Rgba::rgb(150, 150, 150)), (1., Rgba::rgb(200, 200, 200))]
    );
}

#[test]
fn arcgis_round_strokes_match_map_defaults() {
    let f = Folder::new("round-strokes");
    for (cap, join, expected) in [("Round", "Round", 0), ("Butt", "Round", 1), ("Round", "Bevel", 1), ("Square", "Miter", 2)] {
        let mut l = layer();
        let mut m = symbol();
        let stroke = &mut m["symbol"]["symbolLayers"][0]["markerGraphics"][0]["symbol"]["symbolLayers"][1];
        stroke["capStyle"] = json!(cap);
        stroke["joinStyle"] = json!(join);
        l["renderer"] = json!({"type":"CIMSimpleRenderer","symbol":m});
        let mut s = Session::new(Project::default());
        let out = s.run(ID, &f.params(l)).unwrap();
        let notes = out["notes"].as_array().unwrap();
        assert_eq!(notes.len(), expected, "{out}");
        assert!(notes.iter().all(|n| n["loss"] == "dropped.arcgis-setting"));
    }
}

#[test]
fn arcgis_plain_numbers_and_hidden_geometry_are_quiet() {
    let f = Folder::new("plain-numbers");
    let plain = json!({"type":"CIMNumericFormat","alignmentOption":"esriAlignRight","alignmentWidth":0,"roundingOption":"esriRoundNumberOfDecimals","roundingValue":6,"showPlusSign":false,"useSeparator":false,"zeroPad":false});
    for (key, value, count) in [
        ("roundingValue", json!(6), 0),
        ("roundingValue", json!(0), 0),
        ("roundingValue", json!(2), 1),
        ("alignmentWidth", json!(12), 1),
        ("showPlusSign", json!(true), 1),
        ("useSeparator", json!(true), 1),
        ("zeroPad", json!(true), 1),
        ("alignmentOption", json!("esriAlignLeft"), 1),
    ] {
        let mut l = layer();
        let mut format = plain.clone();
        format[key] = value;
        l["featureTable"]["fieldDescriptions"] = json!([{"fieldName":"Shape","visible":false},{"fieldName":"n","numberFormat":format}]);
        let mut s = Session::new(Project::default());
        let out = s.run(ID, &f.params(l)).unwrap();
        let notes = out["notes"].as_array().unwrap();
        assert_eq!(notes.len(), count, "{out}");
        assert!(notes.iter().all(|n| n["loss"] == "dropped.arcgis-setting" && n["text"] == "field number format"));
    }
}
