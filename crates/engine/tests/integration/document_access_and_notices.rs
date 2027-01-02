use crate::common::{new_session, world};
#[cfg(not(target_arch = "wasm32"))]
use crate::process_fixture::isolate_process_test;
use crate::range_server_fixture::serve_files;
use rustgis_engine::{Project, sample};
use serde_json::{Value, json};

/// The default view's sample is built once and copied: two samples share their rows until one
/// changes, a change to one leaves the next as built, and each has its own map and layer identities.
#[test]
fn world_samples_are_copies_of_the_one_built() {
    crate::common::isolate();
    let cities = |p: &Project| p.maps.first().and_then(|m| m.layer_by_name("Cities")).map(|l| l.dataset.features.clone()).unwrap();
    let mut first = sample::world_project();
    let second = sample::world_project();
    assert!(cities(&first).shares(&cities(&second)), "the sample was built again");
    let (a, b) = (first.maps.first().unwrap(), second.maps.first().unwrap());
    assert_ne!(a.instance_id(), b.instance_id());
    assert!(a.layers.iter().zip(&b.layers).all(|(x, y)| x.instance_id() != y.instance_id()));
    let built = cities(&second).value(0, 0).to_value();
    let changed = rustgis_data::Value::Text("changed".into());
    let layer = first.maps.first_mut().and_then(|m| m.layers.iter_mut().find(|l| l.name == "Cities")).unwrap();
    assert!(layer.dataset.features.set_value(0, 0, changed.clone()).is_some());
    assert_eq!(cities(&first).value(0, 0), changed);
    assert_eq!(cities(&second).value(0, 0), built, "a sample copied before the change keeps the built value");
    assert_eq!(cities(&sample::world_project()).value(0, 0), built);
}

/// A registry that lists a platform's package RustGIS can't use (#1821) says so, with which;
/// one read whole says nothing.
#[test]
fn a_skipped_platform_package_is_said() {
    let sha = "a".repeat(64);
    let said = |linux: Value| {
        let registry = json!({"plugins": [{"id": "globe", "name": "Globe", "version": "1.0.0", "packages": {
            "windows": {"package": "globe-windows.rgplugin", "sha256": sha}, "linux": linux}}]});
        let (base, _) = serve_files(vec![
            ("/registry.json".into(), registry.to_string().into_bytes()),
            ("/blocklist.json".into(), br#"{"blocked": []}"#.to_vec()),
        ]);
        let mut s = new_session(Project::default());
        let mark = s.notice_mark();
        let listed = s.run("plugin.registry", &json!({"url": format!("{base}/registry.json")})).unwrap();
        assert_eq!(listed[0]["id"], "globe");
        s.notices_since(mark).iter().filter(|n| n.text.contains("were skipped")).map(|n| n.text.clone()).collect::<Vec<_>>()
    };
    let lossy = said(json!({"package": "globe-linux.rgplugin", "sha256": "abc"}));
    assert_eq!(lossy.len(), 1, "{lossy:?}");
    assert!(lossy[0].starts_with("1 package(s) for a platform") && lossy[0].ends_with(": globe (Linux)"), "{lossy:?}");
    assert_eq!(said(json!({"package": "globe-linux.rgplugin", "sha256": sha})), Vec::<String>::new());
}

/// A script whose lines leave a request (`layer.addUrl` held for the app, no network) and then edit
/// is one undo step; one that only left the request has none (#2637).
#[test]
fn a_script_that_leaves_a_request_and_then_edits_is_one_undo_step() {
    let mut s = new_session(Project::default());
    let undo = s.undo_depth();
    let ask = r#"layer.addUrl {"url": "https://x.org/a.geojson"}"#;
    s.run_leaving_downloads("script.run", &json!({"script": ask})).unwrap();
    assert_eq!(s.take_url_requests().len(), 1);
    assert_eq!(s.undo_depth(), undo, "a request alone is no step");
    let maps = s.project.maps.len();
    s.run_leaving_downloads("script.run", &json!({"script": format!("{ask}\nmap.new {{\"name\": \"B\"}}")})).unwrap();
    assert_eq!(s.take_url_requests().len(), 1);
    assert_eq!(s.undo_depth(), undo + 1, "the edit after the request takes the script's step");
    assert!(s.run("edit.undo", &Value::Null).is_ok());
    assert_eq!(s.project.maps.len(), maps);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cancelling_the_first_world_sample_keeps_the_cached_layers() {
    if isolate_process_test("document_access_and_notices::cancelling_the_first_world_sample_keeps_the_cached_layers") {
        return;
    }
    crate::common::isolate();
    {
        let control = rustgis_analysis::control::Control::cancelled_at_look(2);
        let _probe = rustgis_data::progress::install(Some(control));
        rustgis_data::progress::check().unwrap();
        // The next look would cancel the first bundled read if it inherited this probe.
        let _ = sample::world_project();
        assert!(matches!(rustgis_data::progress::check(), Err(rustgis_data::DataError::Cancelled)));
    }
    let sample = sample::world_project();
    let map = sample.maps.first().unwrap();
    for name in ["Countries", "Lakes", "Rivers", "Cities"] {
        let layer = map.layer_by_name(name).unwrap_or_else(|| panic!("missing sample layer {name}"));
        assert!(!layer.dataset.features.is_empty(), "sample layer {name} is empty");
    }
}

/// A front end that shows a refusal in its own place takes the error notices back, and only those: what else was said, and the
/// count a later mark is taken from, stay as they were.
#[test]
fn error_notices_taken_back_leave_the_other_notices_and_the_count() {
    let mut w = world();
    let first = w.notice_mark();
    w.notify("Said before", false);
    let mark = w.notice_mark();
    w.notify("Said beside", false);
    w.notify("Refused", true);
    w.notify("Another failure of the same run", true);
    w.withdraw_error_notices_since(mark, "Refused");
    let said: Vec<&str> = w.notices_since(mark).iter().map(|n| n.text.as_str()).collect();
    assert_eq!(said, ["Said beside", "Another failure of the same run"], "only the refusal is taken back");
    assert_eq!(w.notices_since(first).len(), 3, "the earlier notice is still counted");
    assert_eq!(w.notice_mark(), mark + 2, "the count falls with the notice taken back");
    w.withdraw_error_notices_since(w.notice_mark(), "Refused");
    assert_eq!(w.notices_since(first).len(), 3, "nothing since the mark: nothing taken back");
}
