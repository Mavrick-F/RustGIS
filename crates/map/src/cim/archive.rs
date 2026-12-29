//! Project members are addressed by CIMPATH, never extracted to disk.
//! CIM v2/v3 GISProject, ProjectItem and Map (https://github.com/Esri/cim-spec).
use super::{Coverage, MAX_BYTES, NoteKind, Project, Report, TOO_LARGE, add_layer, address, check, document, map_settings};
use rustgis_data::{loss::LossCode, progress, zip};
use std::collections::BTreeMap;

const PARTS: usize = 2048;

// Reserved project members, using the normalized CIMPATH. Keep these in
// the inventory for duplicate checks and the expansion budget. A layout
// or map can have the same basename in its own directory.
fn bookkeeping(key: &str) -> bool {
    matches!(
        key,
        "index.json" | "index.xml" | "007index.ind" | "documentinfo.xml" | "documentinfo.json" | "thumbnail.png" | "thumbnail.jpg"
    ) || key.starts_with("metadata/")
        || key.starts_with("thumbnails/")
}

pub const ARCHIVE_TOO_LARGE: &str = "ArcGIS Pro project is too large. Export the chosen map as a .mapx file and import it separately.";

/// Leave room for ZIP headers and the central directory beyond the 32 MiB
/// expansion cap. Plan for the decoded file plus inline base64, the command
/// plan, worker parameters and journal copies, even for a path-only import.
pub fn archive_limit() -> usize {
    rustgis_data::memory::planned(12 << 20, 40 << 20, 16)
}

fn choose(maps: &BTreeMap<String, String>, order: &[String], selected: Option<&str>) -> Result<String, String> {
    if let Some(want) = selected {
        let key = address(want);
        if maps.contains_key(&key) {
            return Ok(key);
        }
        let mut found = maps.iter().filter(|(_, name)| name.eq_ignore_ascii_case(want));
        let (key, _) = found.next().ok_or("No map with that name or address in this project")?;
        if found.next().is_some() {
            return Err("More than one map has that name. Select a map by its CIMPATH address.".into());
        }
        Ok(key.clone())
    } else {
        order
            .iter()
            .find(|id| maps.contains_key(*id))
            .or_else(|| maps.keys().next())
            .cloned()
            .ok_or_else(|| "No maps in this project".into())
    }
}

/// First inventory the project, then decode only the selected map's
/// dependencies again. At most one expanded part and one parse tree live
/// at a time. Unused maps never materialize layers, even shared ones.
///
/// For an F-byte file the input buffer is 1×F, borrowed here without copying.
/// Inline input also costs about 4/3×F per base64 string held by dispatch.
/// The 16×F allowance in [`archive_limit`] is a planning estimate for ingress,
/// not a bound on decompression. Additional memory is the 2,048-member
/// index, up to 8 MiB for one expanded part, its tree (planned at 128×
/// the expanded bytes), the selected map and the report. Compression
/// prevents expressing that extra memory as a fixed multiple of F.
/// Linked datasets have their own reader budgets.
pub fn read_archive(
    bytes: &[u8],
    dir: &str,
    selected: Option<&str>,
    report: &mut Report,
    resources: super::Resources,
) -> Result<(Project, crate::cim::Placements), String> {
    if bytes.len() > archive_limit() {
        return Err(ARCHIVE_TOO_LARGE.into());
    }
    let budget = rustgis_data::memory::planned(256 << 10, 32 << 20, 128);
    let parts = zip::document_parts(bytes, budget, PARTS)?;
    let mut index = BTreeMap::new();
    let mut maps = BTreeMap::new();
    let mut order = Vec::new();
    let mut catalogue = BTreeMap::new();
    let mut root = None;
    progress::begin(parts.len());
    for part in parts {
        check()?;
        let key = address(part.name());
        if key.is_empty() || index.contains_key(&key) {
            return Err("Empty or duplicate ArcGIS project address".into());
        }
        let mut kind = String::new();
        if (key.ends_with(".json") || key.ends_with(".xml")) && !bookkeeping(&key) && !key.starts_with("pictures/") {
            document::parse(&part.read(MAX_BYTES)?, |v| {
                let name = v.get("name").text();
                if name.len() > 256 || v.kind().len() > 256 {
                    return Err(TOO_LARGE.into());
                }
                kind = v.kind().to_owned();
                match kind.as_str() {
                    "CIMGISProject" => {
                        if root.replace(key.clone()).is_some() {
                            return Err("Multiple project catalogues".into());
                        }
                        let version = v.get("version").text();
                        if !version.is_empty() && !matches!(version.split('.').next(), Some("2" | "3")) {
                            return Err("Unsupported ArcGIS Pro document version".into());
                        }
                        let mut c = Coverage {
                            reference_scale: false,
                            name: part.name().into(),
                            report,
                            resources,
                            placements: Default::default(),
                        };
                        // Editor windows and defaults for new items do not change this map.
                        c.rest(
                            v,
                            &[
                                "version",
                                "name",
                                "uRI",
                                "projectItems",
                                "views",
                                "moduleSettings",
                                "viewLayoutXML",
                                "defaultGeoDatabase",
                                "defaultToolbox",
                                "defaultFolder",
                                "sourceModifiedTime",
                                "readOnly",
                                "forceUpdate",
                                "defaultSpatialReference",
                            ],
                        );
                        for item in v.list("projectItems") {
                            check()?;
                            let path = item.get("catalogPath").text();
                            if path.len() > 4096 || order.len() + catalogue.len() >= PARTS {
                                return Err(TOO_LARGE.into());
                            }
                            if item.get("itemType").text() == "Map" {
                                order.push(address(path));
                            } else if matches!(item.get("itemType").text(), "Layout" | "Style") && !path.is_empty() {
                                catalogue.insert(address(path), item.get("itemType").text().to_owned());
                            } else {
                                // Catalogue connections, geoprocessing history and editor preferences.
                                if !matches!(
                                    item.get("itemType").text(),
                                    "GDB"
                                        | "FolderConnection"
                                        | "ServerConnection"
                                        | "LocatorsConnection"
                                        | "GPHistory"
                                        | "GP"
                                        | "DisplayUnitEnvironment"
                                ) {
                                    c.omitted("projectItem", item);
                                }
                                continue;
                            }
                            c.rest(
                                item,
                                &[
                                    "itemType",
                                    "catalogPath",
                                    "name",
                                    "uRI",
                                    "pathHint",
                                    "pathSaveRelative",
                                    "consolidatePath",
                                    "sourceModifiedTime",
                                    "propertiesXML",
                                ],
                            );
                        }
                    }
                    "CIMMap" => {
                        maps.insert(key.clone(), name.into());
                    }
                    _ => {}
                }
                Ok(())
            })?;
        }
        index.insert(key, (part, kind));
        progress::step(1).map_err(|e| e.to_string())?;
    }
    index.remove(&root.ok_or("Missing ArcGIS project catalogue")?);
    // External catalogue documents may have no corresponding ZIP member.
    for path in &order {
        check()?;
        if !index.contains_key(path) {
            report.lost(path, NoteKind::Skipped, LossCode::DroppedArcgisDocument, "CIMMap");
        }
    }
    for (path, kind) in catalogue {
        check()?;
        if !index.contains_key(&path) {
            report.lost(&path, NoteKind::Skipped, LossCode::DroppedArcgisDocument, kind);
        }
    }
    let key = choose(&maps, &order, selected)?;
    let (map, _) = index.remove(&key).ok_or("Missing map part")?;
    let mut project = Project::default();
    let mut c = Coverage { reference_scale: false, name: map.name().into(), report, resources, placements: Default::default() };
    let mut todo = Vec::new();
    document::parse(&map.read(MAX_BYTES)?, |v| {
        let name = v.get("name").text();
        project.title = if name.is_empty() { "ArcGIS Pro".into() } else { name.into() };
        c.name.clone_from(&project.title);
        map_settings(v, &mut project, &mut c);
        for layer in v.list("layers").into_iter().rev() {
            check()?;
            if todo.len() >= 512 || layer.text().len() > 4096 {
                return Err(TOO_LARGE.into());
            }
            todo.push((address(layer.text()), None, true, 0));
        }
        Ok(())
    })?;
    let mut visited = 0;
    while let Some(place) = todo.pop() {
        check()?;
        visited += 1;
        if visited > 512 || place.0.len() > 4096 {
            return Err(TOO_LARGE.into());
        }
        if !index.get(&place.0).is_some_and(|(_, kind)| kind.ends_with("Layer")) {
            c.name.clone_from(&project.title);
            c.lost(LossCode::DroppedArcgisLayer, &place.0);
            continue;
        }
        let (part, _) = index.remove(&place.0).ok_or("Missing layer part")?;
        document::parse(&part.read(MAX_BYTES)?, |v| add_layer(v, place, &mut todo, dir, &mut c, &mut project))?;
    }
    for (key, (part, kind)) in index {
        check()?;
        if bookkeeping(&key) || matches!(kind.as_str(), "CIMDocumentInfo" | "metadata") {
            continue;
        }
        c.report.lost(part.name(), NoteKind::Skipped, LossCode::DroppedArcgisDocument, if kind.is_empty() { part.name() } else { &kind });
    }
    check()?;
    if project.layers.is_empty() {
        return Err("No supported layers in this ArcGIS Pro map".into());
    }
    Ok((project, c.placements))
}
