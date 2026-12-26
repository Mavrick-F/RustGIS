//! Inspect the entire extracted package, including reused package folders.
//! Only paths in this inventory may be selected by the caller.
use super::{Report, Session, Value, cim, parse_bytes, ps, qgis};
use rustgis_data::{loss::LossCode, package, progress};
use rustgis_map::qgis::NoteKind;
use std::{collections::BTreeMap, path::Path};

fn inventory(folder: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut pending = vec![(folder.to_owned(), 0)];
    let mut files = BTreeMap::new();
    let mut remaining = 16usize << 20;
    let mut count = 0;
    while let Some((dir, depth)) = pending.pop() {
        progress::check().map_err(|e| e.to_string())?;
        if depth > 64 || dir.symlink_metadata().map_err(|e| e.to_string())?.is_symlink() {
            return Err("Invalid package directory".into());
        }
        for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
            progress::check().map_err(|e| e.to_string())?;
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            count += 1;
            remaining = remaining.checked_sub(path.as_os_str().len()).ok_or(cim::TOO_LARGE)?;
            if count > 200_000 {
                return Err(cim::TOO_LARGE.into());
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                pending.push((path, depth + 1));
            } else if kind.is_file() {
                let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
                if matches!(
                    ext.as_str(),
                    "aprx"
                        | "mapx"
                        | "lyrx"
                        | "pagx"
                        | "stylx"
                        | "mxd"
                        | "lyr"
                        | "style"
                        | "sxd"
                        | "3dd"
                        | "aptx"
                        | "ppkx"
                        | "mpkx"
                        | "lpkx"
                        | "rptx"
                        | "bmapx"
                        | "mapt"
                ) {
                    let relative = path.strip_prefix(folder).ok().and_then(Path::to_str).ok_or("Invalid package path")?;
                    if relative.len() > 4096 {
                        return Err(cim::TOO_LARGE.into());
                    }
                    let key = relative.replace(std::path::MAIN_SEPARATOR, "/");
                    if key.contains('\\') || files.insert(key, ext).is_some() {
                        return Err("Ambiguous package path".into());
                    }
                }
            } else {
                return Err("Unexpected link or special file in package".into());
            }
        }
    }
    Ok(files)
}

pub(super) fn open(s: &Session, p: &Value, path: &str) -> Result<qgis::Parsed, String> {
    let folder = s.packages_folder().ok_or("No folder for unpacking ArcGIS packages")?;
    let unpacked = package::unpack_within(Path::new(path), &folder, Default::default()).map_err(|e| e.to_string())?;
    let files = inventory(&unpacked.folder)?;
    let preferred = match unpacked.info.kind.as_str() {
        "Layer Package" => "lyrx",
        "Map Package" => "mapx",
        _ => "aprx",
    };
    let mut report = Report::default();
    let mut best = None;
    for (key, ext) in &files {
        progress::check().map_err(|e| e.to_string())?;
        if ps(p, "document").is_some_and(|doc| doc != key) {
            continue;
        }
        let rank = match ext.as_str() {
            e if e == preferred => 0,
            "aprx" => 1,
            "mapx" => 2,
            "lyrx" => 3,
            _ => continue,
        };
        if best.is_none_or(|(r, _)| rank < r) {
            best = Some((rank, key));
        }
    }
    let (_, chosen) = best.ok_or("No matching project, map or layer document in this package")?;
    for (key, ext) in &files {
        progress::check().map_err(|e| e.to_string())?;
        if key != chosen {
            report.lost(key, NoteKind::Skipped, LossCode::DroppedArcgisDocument, ext);
        }
    }
    let file = unpacked.folder.join(chosen);
    let bytes = crate::project::read_file(&file, cim::MAX_BYTES as u64)?;
    let dir = ps(p, "dir").filter(|d| !d.trim().is_empty()).or_else(|| file.parent()?.to_str()).ok_or("Invalid package folder")?;
    parse_bytes(&bytes, dir, ps(p, "map"), report)
}
