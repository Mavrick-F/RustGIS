//! Package archives and test sessions that unpack them into private folders.

use super::{Project, Session, new_session};

/// A folder of a test's own, removed after it.
pub struct Dir(pub std::path::PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn dir(name: &str) -> Dir {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = Dir(std::env::temp_dir().join(format!("rustgis-{name}-{}-{nanos}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    dir
}

pub const PKINFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<pkinfo><name>Chile</name><version>3.1</version><type>Project Package</type></pkinfo>"#;

pub fn point(name: &str, x: f64, y: f64) -> String {
    format!(
        r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{"name":"{name}"}},"geometry":{{"type":"Point","coordinates":[{x},{y}]}}}}]}}"#
    )
}

pub const GPX: &str = r#"<?xml version="1.0"?><gpx version="1.1" creator="t" xmlns="http://www.topografix.com/GPX/1/1">
<wpt lat="-33.4" lon="-70.6"><name>Santiago</name></wpt>
<trk><name>Ride</name><trkseg><trkpt lat="-33.4" lon="-70.6"/><trkpt lat="-33.5" lon="-70.7"/></trkseg></trk></gpx>"#;

/// A 7z archive of `files`, as ArcGIS writes a package (LZMA, not solid).
pub fn package(files: &[(&str, &str)]) -> Vec<u8> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod};
    let mut w = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    w.set_content_methods(vec![EncoderMethod::LZMA.into()]);
    for (name, text) in files {
        w.push_archive_entry(ArchiveEntry::new_file(name), Some(std::io::Cursor::new(text.as_bytes().to_vec()))).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// The sample package: its description, an old and a new version folder, common data, and what
/// isn't data (a project, a map, a toolbox, a style).
pub fn chile() -> Vec<u8> {
    let (santiago, valpo, old) = (point("Santiago", -70.6, -33.4), point("Valparaiso", -71.6, -33.0), point("Old", 0.0, 0.0));
    package(&[
        ("esriinfo/item.pkinfo", PKINFO),
        ("commondata/userdata/capital.geojson", &santiago),
        ("p20/chile/towns.geojson", &old),
        ("p20/chile.aprx", "old project"),
        ("p30/chile/towns.geojson", &valpo),
        ("p30/chile/trip.gpx", GPX),
        ("p30/chile.aprx", "project"),
        ("p30/chile.mapx", "map"),
        ("p30/tools.atbx", "toolbox"),
        ("p30/house.stylx", "style"),
    ])
}

/// A session that unpacks packages to `dir`'s `Packages` folder.
pub fn session(dir: &Dir) -> Session {
    let mut s = new_session(Project::default());
    s.set_packages_folder(Some(dir.0.join("Packages")));
    s
}

pub fn names(s: &Session) -> Vec<String> {
    let mut names: Vec<String> = s.map().layers.iter().map(|l| l.name.clone()).collect();
    names.sort();
    names
}
