//! Minimal project and package members written from the CIM v2/v3 specifications.
use super::{
    ID, Session,
    tests::{Folder, layer},
};
use crate::Project;
use serde_json::{Value, json};
use std::io::Cursor;

fn archive(extra: &[(&str, Value)]) -> Vec<u8> {
    with_catalogue(
        extra,
        json!({"type":"CIMGISProject","version":"3.1","projectItems":[{"itemType":"Map","catalogPath":"CIMPATH=map/z.json"}]}),
    )
}

fn with_catalogue(extra: &[(&str, Value)], catalogue: Value) -> Vec<u8> {
    let mut entries = vec![
        ("GISProject.json".to_string(), catalogue.to_string().into_bytes()),
        (
            "map/z.json".into(),
            json!({"type":"CIMMap","name":"Main","spatialReference":{"wkid":102100},"layers":["CIMPATH=map/group.json"]})
                .to_string()
                .into_bytes(),
        ),
        (
            "map/group.json".into(),
            json!({"type":"CIMGroupLayer","name":"Places","layers":["CIMPATH=map/towns.json"]}).to_string().into_bytes(),
        ),
        ("map/towns.json".into(), layer().to_string().into_bytes()),
    ];
    entries.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string().into_bytes())));
    rustgis_data::zip::write(&entries).unwrap()
}

fn map(name: &str) -> Value {
    json!({"type":"CIMMap","name":name,"layers":["CIMPATH=map/towns.json"]})
}

fn omitted(out: &Value) -> Vec<&str> {
    out["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| {
            assert_eq!(note["loss"], "dropped.arcgis-document", "{out}");
            assert_eq!(note["count"], 1);
            note["layer"].as_str().unwrap()
        })
        .collect()
}

#[test]
fn arcgis_archive_catalogue_paths_and_editor_state_are_quiet() {
    let f = Folder::new("catalogue-settings");
    let path = f.0.join("places.aprx");
    let catalogue = json!({"type":"CIMGISProject","defaultFolder":".","viewLayoutXML":"editor",
        "projectItems":[{"type":"CIMProjectItem","itemType":"Map","catalogPath":"CIMPATH=map/z.json","pathSaveRelative":true},
        {"type":"CIMProjectItem","itemType":"FolderConnection","catalogPath":"."},
        {"type":"CIMProjectItem","itemType":"Layout","catalogPath":"CIMPATH=layout/page.json","consolidatePath":false}]});
    std::fs::write(&path, with_catalogue(&[], catalogue)).unwrap();
    let mut s = Session::new(Project::default());
    assert_eq!(omitted(&s.run(ID, &json!({"path":path})).unwrap()), ["layout/page.json"]);
}

#[test]
fn arcgis_archive_counts_documents_without_catalogue_bookkeeping() {
    let f = Folder::new("catalogue");
    let path = f.0.join("towns.aprx");
    let mut extra = vec![
        ("007Index.ind", json!(null)),
        ("Index.json", json!({})),
        ("DocumentInfo.xml", json!({})),
        ("Metadata/towns.xml", json!({})),
        ("Thumbnails/preview.dat", json!(null)),
        ("Thumbnail.png", json!(null)),
    ];
    let mut s = Session::new(Project::default());
    let params = json!({"path":path});
    std::fs::write(&path, archive(&extra)).unwrap();
    assert_eq!(s.run(ID, &params).unwrap()["notes"], json!([]));

    extra.push(("layout/thumbnail.json", json!({"type":"CIMLayout"})));
    extra.push(("tasks/a.dat", json!(null)));
    std::fs::write(&path, archive(&extra)).unwrap();
    assert_eq!(omitted(&s.run(ID, &params).unwrap()), ["layout/thumbnail.json", "tasks/a.dat"]);
}

#[test]
fn arcgis_archive_catalog_order_shared_layer_and_undo() {
    let f = Folder::new("project");
    let path = f.0.join("maps.aprx");
    std::fs::write(&path, archive(&[])).unwrap();
    let mut s = Session::new(Project::default());
    let before = s.project.maps.len();
    let p = json!({"path":path});
    assert_eq!(s.run(ID, &p).unwrap()["notes"], json!([]));
    assert_eq!(s.map().name, "Main");
    assert_eq!(s.map().groups.len(), 1);
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
    assert!(s.undo());
    assert_eq!(s.project.maps.len(), before);
    std::fs::write(
        &path,
        archive(&[
            ("map/a.json", map("Inset")),
            ("layout/a.json", json!({"type":"CIMLayout"})),
            ("tables/A.json", json!({"type":"CIMStandaloneTable"})),
        ]),
    )
    .unwrap();
    let out = s.run(ID, &p).unwrap();
    assert_eq!(s.map().name, "Main");
    assert_eq!(omitted(&out), ["layout/a.json", "map/a.json", "tables/A.json"]);
    assert!(s.notices.iter().any(|n| n.text.contains("3 documents") && n.text.contains("layout/a.json") && n.text.contains("map/a.json")));
    for select in ["Inset", "CIMPATH=MAP/A.json"] {
        let out = s.run(ID, &json!({"path":path,"map":select})).unwrap();
        assert_eq!(s.map().name, "Inset");
        assert_eq!(s.map().groups.len(), 0);
        assert_eq!(s.map().layers.len(), 1);
        assert_eq!(omitted(&out), ["layout/a.json", "map/group.json", "map/z.json", "tables/A.json"]);
        assert!(s.undo());
    }
}

#[test]
fn arcgis_archive_refuses_ambiguous_invalid_or_missing_selections() {
    use base64::Engine;
    let mut s = Session::new(Project::default());
    let before = s.project.maps.len();
    let data = base64::engine::general_purpose::STANDARD.encode(archive(&[("map/a.json", map("Main"))]));
    for select in [json!("Main"), json!("missing"), json!(""), json!(false)] {
        assert!(s.run(ID, &json!({"data":data,"map":select})).is_err());
    }
    let bad = base64::engine::general_purpose::STANDARD.encode(archive(&[("Map/Z.JSON", map("Different"))]));
    assert!(s.run(ID, &json!({"data":bad})).unwrap_err().contains("duplicate"));
    assert_eq!(s.project.maps.len(), before);
    s.run(ID, &json!({"data":data,"map":"map/a.json"})).unwrap();
    assert_eq!(s.map().groups.len(), 0);
}

#[test]
fn arcgis_archive_cancel_during_inventory() {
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
    let f = Folder::new("inventory");
    let path = f.0.join("cancel.aprx");
    std::fs::write(&path, archive(&[("end.json", json!({"type":"CIMGISProject"}))])).unwrap();
    let mut s = Session::new(Project::default());
    let before = s.project.maps.len();
    let probe = Arc::new(Stop(AtomicBool::new(false)));
    let _guard = rustgis_data::progress::install(Some(probe.clone()));
    let error = s.run(ID, &json!({"path":path})).unwrap_err();
    assert!(probe.0.load(Ordering::SeqCst));
    assert!(error.contains(&rustgis_data::DataError::Cancelled.to_string()), "{error}");
    assert_eq!(s.project.maps.len(), before);
}

#[test]
fn arcgis_archive_nested_package_inventory_and_document_choice() {
    use crate::cmd::reads;
    use rustgis_analysis::control::Control;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod};
    let f = Folder::new("package");
    let path = f.0.join("places.mpkx");
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    writer.set_content_methods(vec![EncoderMethod::LZMA.into()]);
    let doc = |name| json!({"type":"CIMMapDocument","mapDefinition":map(name),"layerDefinitions":[layer()]}).to_string();
    for (name, text) in [
        ("esriinfo/item.pkinfo", "<pkinfo><name>T</name><version>3.1</version><type>Map Package</type></pkinfo>".to_string()),
        ("z.mapx", doc("Last")),
        ("a/b/c/d.mapx", doc("First")),
        ("a/b/s.stylx", String::new()),
        ("a/b/p.aprx", String::new()),
        ("l.lyrx", String::new()),
        ("a/layout.pagx", String::new()),
    ] {
        writer.push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(text.into_bytes()))).unwrap();
    }
    std::fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();
    let mut s = Session::new(Project::default());
    s.set_packages_folder(Some(f.0.join("Packages")));
    let mut p = json!({"path":path,"dir":f.0});
    let job = reads::read_ahead(&mut s, ID, &p).unwrap();
    let out = reads::read_land(&mut s, job.run(&Control::new()).unwrap()).unwrap();
    assert_eq!(s.map().name, "First");
    assert_eq!(omitted(&out), ["a/b/p.aprx", "a/b/s.stylx", "a/layout.pagx", "l.lyrx", "z.mapx"]);
    assert_eq!(s.losses_given().iter().filter(|(code, _)| code.spec().id == "dropped.arcgis-document").count(), 1);
    assert!(s.undo());
    p["document"] = json!("z.mapx");
    let out = s.run(ID, &p).unwrap();
    assert_eq!(s.map().name, "Last");
    assert_eq!(omitted(&out), ["a/b/c/d.mapx", "a/b/p.aprx", "a/b/s.stylx", "a/layout.pagx", "l.lyrx"]);
    for path in ["a/b/s.stylx", "../../../x.mapx", "unknown"] {
        p["document"] = json!(path);
        assert!(s.run(ID, &p).is_err());
    }
}

#[test]
fn arcgis_archive_larger_than_a_part_opens_by_path_and_base64() {
    use base64::Engine;
    let f = Folder::new("large-project");
    let path = f.0.join("many.aprx");
    let mut entries = rustgis_data::zip::read(&archive(&[])).unwrap();
    // Two incompressible resources. Generate them here so the fixture stays tiny.
    let mut seed = 1u32;
    for name in ["pictures/a.bin", "pictures/b.bin"] {
        let mut bytes = Vec::with_capacity(4 << 20);
        for _ in 0..(1 << 20) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            bytes.extend_from_slice(&seed.to_le_bytes());
        }
        entries.push((name.into(), bytes));
    }
    let zip = rustgis_data::zip::write(&entries).unwrap();
    drop(entries);
    assert!(zip.len() > 8 << 20);
    std::fs::write(&path, &zip).unwrap();
    let mut s = Session::new(Project::default());
    let result = s.run(ID, &json!({"path":path})).unwrap();
    assert_eq!(result["notes"].as_array().unwrap().len(), 2);
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
    let data = base64::engine::general_purpose::STANDARD.encode(zip);
    s.run(ID, &json!({"data":data,"dir":f.0})).unwrap();
    assert_eq!(s.map().layer_by_name("Towns").unwrap().dataset.features.len(), 1);
}

#[test]
fn arcgis_archive_past_ceiling_suggests_exporting_a_map() {
    let f = Folder::new("archive-ceiling");
    let path = f.0.join("large.aprx");
    std::fs::File::create(&path).unwrap().set_len((40 << 20) + 1).unwrap();
    let mut s = Session::new(Project::default());
    let before = s.project.maps.len();
    let error = s.run(ID, &json!({"path":path})).unwrap_err();
    assert!(error.contains("too large") && error.contains(".mapx"), "{error}");
    assert_eq!(before, s.project.maps.len());
}
