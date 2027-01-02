//! Internals checked while adding ArcGIS packages.

use super::esri_package_fixture::{chile, dir, names, session};
use serde_json::json;

/// The app's route: the address is left to it, and what landed is added as it was unpacked and
/// read off the window, or unpacked as it is added.
#[test]
fn a_package_the_app_downloaded_is_added_as_it_was_read() {
    use crate::cmd::raster::{download_page, read_download_package};
    let dir = dir("package-landed");
    let mut s = session(&dir);
    s.leave_downloads = true;
    let url = "https://example.org/d/Chile.PPKX?k=1";
    s.run("layer.addUrl", &json!({"url": url})).unwrap();
    assert_eq!(s.url_requests.len(), 1);
    let p = json!({"layer": "p30/chile/towns.geojson"});
    let (name, ..) = download_page(url, &p, &chile()).expect("read off the window");
    assert_eq!(name, "Chile.PPKX");
    let chosen = dir.0.join("Chosen");
    let read = read_download_package(&name, &chile(), Some(&chosen), &p).unwrap().unwrap();
    assert!(chosen.join("Chile").is_dir() && s.map().layers.is_empty());
    let id = s.download_started();
    assert!(s.download_landed_page(id, chile(), name.clone(), &p, read));
    // An option given as null, and a blank name, is one left out.
    let result = s.run("layer.addDownload", &json!({"id": id, "url": url, "layer": p["layer"], "x": null, "name": " "})).unwrap();
    assert_eq!(names(&s), ["towns"]);
    assert_eq!(result["package"]["folder"], json!(chosen.join("Chile").display().to_string()));
    // Read for some of its datasets, the read is taken for those and no others.
    let picked = json!({"layers": ["p30/chile/towns.geojson"]});
    let read = read_download_package(&name, &chile(), Some(&chosen), &picked).unwrap().unwrap();
    let id = s.download_started();
    assert!(s.download_landed_page(id, chile(), name.clone(), &picked, read));
    let result = s.run("layer.addDownload", &json!({"id": id, "url": url, "layers": picked["layers"]})).unwrap();
    assert_eq!((names(&s).len(), &result["package"]["folder"]), (2, &json!(chosen.join("Chile").display().to_string())));
    s.run("edit.undo", &json!({})).unwrap();
    let read = read_download_package(&name, &chile(), Some(&chosen), &picked).unwrap().unwrap();
    let id = s.download_started();
    assert!(s.download_landed_page(id, chile(), name.clone(), &picked, read));
    let other = json!(["commondata/userdata/capital.geojson"]);
    s.run("layer.addDownload", &json!({"id": id, "url": url, "layers": other})).unwrap();
    assert!(names(&s).len() == 2 && names(&s).iter().any(|n| n == "capital"), "{:?}", names(&s));
    s.run("edit.undo", &json!({})).unwrap();
    // Nor for one asked for under another name.
    let read = read_download_package(&name, &chile(), Some(&chosen), &p).unwrap().unwrap();
    let id = s.download_started();
    assert!(s.download_landed_page(id, chile(), name.clone(), &p, read));
    s.run("layer.addDownload", &json!({"id": id, "url": url, "layer": p["layer"], "name": "Ports"})).unwrap();
    assert!(names(&s).len() == 2 && names(&s).iter().any(|n| n == "Ports"), "{:?}", names(&s));
    s.run("edit.undo", &json!({})).unwrap();
    let id = s.download_started();
    assert!(s.download_landed(id, chile()));
    s.run("layer.addDownload", &json!({"id": id, "url": url})).unwrap();
    assert_eq!(names(&s).len(), 6);
    assert!(dir.0.join("Packages").join("Chile").is_dir());
    assert!(s.work.downloaded.is_empty() && s.work.landed_pages.is_empty());
    // Any other file isn't one, and with no folder to unpack to a package says so.
    assert!(read_download_package("a.zip", &chile(), None, &p).is_none());
    let error = read_download_package(&name, &chile(), None, &p).unwrap().err().unwrap();
    assert!(error.contains("there is no folder to unpack packages to"), "{error}");
}

/// Unpacking writes to a folder on this computer: asked of a package's address, `layer.addUrl`
/// reaches files too.
#[test]
fn a_package_s_address_reaches_files_as_well_as_the_network() {
    use crate::policy::Effect;
    let spec = crate::cmd::spec("layer.addUrl").unwrap();
    let reach = |url: &str| spec.param_effects.map(|extra| extra(&json!({"url": url}))).unwrap();
    assert!(reach(" https://example.org/d/Chile.ppkx?k=1").contains(Effect::Files));
    assert!(!reach("https://example.org/d/towns.geojson?like=Chile.ppkx").contains(Effect::Files));
}
