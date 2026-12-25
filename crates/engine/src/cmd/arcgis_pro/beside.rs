//! Finds a document's data that isn't where the document says, in the folders around it: a project
//! copied or shared keeps the addresses of the computer it was made on, with its data beside it, or
//! in a geodatabase that was renamed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rustgis_data::Dataset;
use rustgis_data::arcade::Codes;
use rustgis_data::loss::LossCode;
use rustgis_map::cim::{LookUp, NoteKind, Source, table_value};
use rustgis_map::qgis::{Project, Report};

/// How deep the folders below the document are looked in, and those of the folder that holds its.
const DEPTH: usize = 4;
const DEPTH_ABOVE: usize = 2;
/// The most names looked at.
const MAX_LOOKED: usize = 20_000;
/// The most geodatabases asked which tables they hold.
const MAX_ASKED: usize = 32;

/// The files and geodatabases around a document, the nearest first.
struct Around {
    found: Vec<PathBuf>,
    /// The tables of each geodatabase asked, in lower case.
    tables: HashMap<PathBuf, HashSet<String>>,
}

impl Around {
    fn of(dir: &Path) -> Result<Around, String> {
        let mut found = Vec::new();
        let mut looked = 0;
        let mut met = HashSet::new();
        let mut todo = std::collections::VecDeque::from([(dir.to_path_buf(), DEPTH)]);
        if let Some(above) = std::fs::canonicalize(dir).ok().and_then(|d| d.parent().map(Path::to_path_buf)) {
            todo.push_back((above, DEPTH_ABOVE));
        }
        while let Some((dir, depth)) = todo.pop_front() {
            rustgis_data::progress::check().map_err(|e| e.to_string())?;
            if !met.insert(std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone())) {
                continue;
            }
            let mut here: Vec<_> =
                std::fs::read_dir(&dir).into_iter().flatten().flatten().take(MAX_LOOKED.saturating_sub(looked)).collect();
            looked += here.len();
            here.sort_by_key(std::fs::DirEntry::file_name);
            for e in here {
                let Ok(kind) = e.file_type() else { continue };
                let geodatabase = e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb"));
                if kind.is_file() || (kind.is_dir() && geodatabase) {
                    found.push(e.path());
                } else if kind.is_dir() && depth > 1 && !e.file_name().to_string_lossy().starts_with('.') {
                    todo.push_back((e.path(), depth - 1));
                }
            }
        }
        Ok(Around { found, tables: HashMap::new() })
    }

    /// Whether the geodatabase at `path` holds `table` (`owner.table` by its last part too).
    fn holds(&mut self, path: &Path, table: &str) -> bool {
        if !self.tables.contains_key(path) {
            if self.tables.len() >= MAX_ASKED {
                return false;
            }
            let listed = rustgis_data::filegdb::list(path).map(|l| l.entries).unwrap_or_default();
            self.tables.insert(path.to_path_buf(), listed.iter().map(|e| e.name.to_lowercase()).collect());
        }
        self.tables.get(path).is_some_and(|t| t.contains(&table.to_lowercase()))
    }

    /// Where the data `path` names is instead: the nearest file of its name; for a geodatabase, one
    /// of its name that holds the table, or the only one there that does.
    fn instead(&mut self, path: &str, table: Option<&str>) -> Option<PathBuf> {
        let path = Path::new(path);
        let name = path.file_name()?.to_str()?;
        let same = |p: &Path| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name));
        let named: Vec<PathBuf> = self.found.iter().filter(|p| same(p)).cloned().collect();
        let geodatabase = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gdb"));
        let (true, Some(table)) = (geodatabase, table) else { return named.into_iter().next() };
        if let Some(p) = named.iter().find(|p| self.holds(p, table)) {
            return Some(p.clone());
        }
        let all: Vec<PathBuf> =
            self.found.iter().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gdb"))).take(MAX_ASKED).cloned().collect();
        let mut holding = all.into_iter().filter(|p| self.holds(p, table));
        let one = holding.next()?;
        // (Two hold a table of that name: which is meant can't be told.)
        holding.next().is_none().then_some(one)
    }
}

/// Finds the data of one document's layers, and what its codes stand for.
pub(super) struct Finder {
    dir: String,
    around: Option<Around>,
    moved: HashMap<(String, Option<String>), Option<PathBuf>>,
    codes: HashMap<(String, String), Option<Codes>>,
}

impl Finder {
    /// For a document in the folder `dir` (empty when it has none).
    pub(super) fn new(dir: &str) -> Finder {
        Finder { dir: dir.to_string(), around: None, moved: HashMap::new(), codes: HashMap::new() }
    }

    /// Where the data at `path` is instead, when it isn't there but around the document.
    fn instead(&mut self, path: &str, table: Option<&str>) -> Result<Option<PathBuf>, String> {
        if self.dir.is_empty() || path.contains("://") || path.trim().is_empty() {
            return Ok(None);
        }
        let key = (path.to_string(), table.map(str::to_string));
        if let Some(known) = self.moved.get(&key) {
            return Ok(known.clone());
        }
        let new = if Path::new(path).exists() {
            None
        } else {
            let around = match &mut self.around {
                Some(a) => a,
                none => none.insert(Around::of(Path::new(&self.dir))?),
            };
            around.instead(path, table)
        };
        self.moved.insert(key, new.clone());
        Ok(new)
    }

    /// The attribute table of the raster at `path` (the raster `layer` of a geodatabase): the file
    /// `<raster>.vat.dbf` beside it, or its table in the geodatabase.
    fn values(&mut self, path: &str, layer: Option<&str>) -> Option<Dataset> {
        let at = self.instead(path, layer).ok()?.unwrap_or_else(|| PathBuf::from(path));
        if at.extension().is_some_and(|e| e.eq_ignore_ascii_case("gdb")) {
            let table = format!("VAT_{}", layer?);
            let read = rustgis_data::filegdb::read_dir(&at, Some(&table)).ok()?;
            return read.layers.into_iter().map(|(d, _)| d).next();
        }
        let name = at.file_name()?.to_str()?;
        let stem = at.file_stem()?.to_str()?;
        let files = [format!("{name}.vat.dbf"), format!("{name}.VAT.DBF"), format!("{stem}.vat.dbf"), format!("{stem}.VAT.DBF")];
        let file = files.into_iter().map(|f| at.with_file_name(f)).find(|f| f.is_file())?;
        rustgis_data::io::read_path(&file).ok().map(|(d, _)| d)
    }
}

impl LookUp for Finder {
    fn codes(&mut self, source: &Source) -> Option<Codes> {
        let Source::File { path, layer: Some(table), .. } = source else { return None };
        // (Stopped, the search for data that follows says so.)
        let at = self.instead(path, Some(table)).ok()?.unwrap_or_else(|| PathBuf::from(path));
        if !at.extension().is_some_and(|e| e.eq_ignore_ascii_case("gdb")) || !at.is_dir() {
            return None;
        }
        let key = (at.to_string_lossy().into_owned(), table.to_lowercase());
        self.codes.entry(key).or_insert_with(|| rustgis_data::filegdb::codes(&at, table)).clone()
    }

    fn cells(&mut self, source: &Source, field: &str) -> Option<HashMap<String, Vec<f64>>> {
        let Source::File { path, layer, .. } = source else { return None };
        let table = self.values(path, layer.as_deref())?;
        // (A joined or DBF field may be cut to its first ten characters.)
        let short: String = field.chars().take(10).collect();
        let (cell, field) = (table.field_index("Value")?, table.field_index(field).or_else(|| table.field_index(&short))?);
        let mut out: HashMap<String, Vec<f64>> = HashMap::new();
        for row in 0..table.features.len() {
            if let Some(n) = table.value(row, cell).as_f64() {
                out.entry(table_value(&table.value(row, field).to_string())).or_default().push(n);
            }
        }
        Some(out)
    }
}

impl Finder {
    /// Points each layer whose data isn't where the document says at the same data around it, and
    /// notes it.
    pub(super) fn find(&mut self, projects: &mut [Project], report: &mut Report) -> Result<(), String> {
        for l in projects.iter_mut().flat_map(|p| &mut p.layers) {
            let (path, table) = match &mut l.source {
                Source::File { path, layer, .. } => (path, layer.clone()),
                Source::Csv { path, .. } => (path, None),
                _ => continue,
            };
            let Some(new) = self.instead(path, table.as_deref())? else { continue };
            let text = format!(
                "its data, not found where the file says ({}): read from {} beside it",
                shown(Path::new(path.as_str())),
                shown(&new)
            );
            *path = new.to_string_lossy().into_owned();
            report.lost(&l.name, NoteKind::Approximated, LossCode::AssumedArcgisData, text);
        }
        Ok(())
    }
}

/// A path by its last two names.
fn shown(p: &Path) -> String {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    p.parent().map_or_else(|| name(p), |d| format!("{}/{}", name(d), name(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_moved_beside_the_document_is_found() {
        let root = super::super::portal::Scratch::new().unwrap();
        let docs = root.0.join("project/maps");
        std::fs::create_dir_all(docs.join("Data")).unwrap();
        std::fs::write(docs.join("Data/Roads.SHP"), b"x").unwrap();
        std::fs::write(root.0.join("project/towns.csv"), b"x").unwrap();
        std::fs::write(docs.join("here.shp"), b"x").unwrap();
        let read = |path: &str| {
            let text = serde_json::json!({"type": "CIMLayerDocument", "layers": ["CIMPATH=a.json"], "layerDefinitions": [
                {"type": "CIMFeatureLayer", "name": "A", "uRI": "CIMPATH=a.json", "visibility": true,
                 "featureTable": {"type": "CIMFeatureTable", "dataConnection": {"type": "CIMStandardDataConnection",
                    "workspaceConnectionString": format!("DATABASE={path}"), "workspaceFactory": "Shapefile", "dataset": "Roads.shp"}},
                 "renderer": {"type": "CIMSimpleRenderer"}}]});
            let mut report = Report::default();
            let mut images = |_: &str, _: Option<&rustgis_map::qgis::SvgColours>| Err(("", false));
            let dir = docs.to_string_lossy().into_owned();
            let mut made = rustgis_map::cim::read_projects(text.to_string().as_bytes(), &dir, &mut images, &mut report).unwrap();
            Finder::new(&dir).find(&mut made, &mut report).unwrap();
            let Source::File { path, .. } = made[0].layers[0].source.clone() else { panic!("{:?}", made[0].layers[0].source) };
            (path, report.notes.iter().any(|n| n.loss == Some(LossCode::AssumedArcgisData)))
        };
        let (path, said) = read(r"C:\Users\x\Data");
        assert!(path.ends_with("Data/Roads.SHP") && said, "{path}");
        // Where the file says: nothing to say.
        std::fs::write(docs.join("Roads.shp"), b"x").unwrap();
        let (path, said) = read(".");
        assert!(path.ends_with("maps/Roads.shp") && !said, "{path}");
    }

    #[test]
    fn a_file_not_there_stays_as_it_was() {
        let root = super::super::portal::Scratch::new().unwrap();
        let mut around = Around::of(&root.0).unwrap();
        assert_eq!(around.instead("/no/such/quite-unlikely-name.shp", None), None);
        assert_eq!(around.instead("/no/such/quite-unlikely-name.gdb", Some("quite unlikely")), None);
    }

    /// A dBASE III table of a number and a text of `width`.
    fn dbf(rows: &[(i64, &str)]) -> Vec<u8> {
        let (number, text) = (6usize, 10usize);
        let mut out = vec![3, 124, 1, 1];
        out.extend((rows.len() as u32).to_le_bytes());
        out.extend((32 + 2 * 32 + 1u16).to_le_bytes());
        out.extend((1 + number as u16 + text as u16).to_le_bytes());
        out.extend([0; 20]);
        for (name, kind, width) in [("VALUE", b'N', number), ("COVER", b'C', text)] {
            let mut field = [0u8; 32];
            field[..name.len()].copy_from_slice(name.as_bytes());
            field[11] = kind;
            field[16] = width as u8;
            out.extend(field);
        }
        out.push(13);
        for (n, t) in rows {
            out.extend(format!(" {n:>number$}{t:<text$}").bytes());
        }
        out.push(26);
        out
    }

    #[test]
    fn a_rasters_attribute_table_beside_it_gives_the_cells_of_a_class() {
        let root = super::super::portal::Scratch::new().unwrap();
        std::fs::write(root.0.join("land.tif"), b"x").unwrap();
        std::fs::write(root.0.join("land.tif.vat.dbf"), dbf(&[(4, "Wood"), (5, "Lake"), (7, "Wood")])).unwrap();
        // The document names a folder of another computer: the raster is found around it, and its table.
        let source = |file: &str| Source::File { path: format!("/no/such/folder/{file}"), layer: None, subset: None, ignored: Vec::new() };
        let mut finder = Finder::new(&root.0.to_string_lossy());
        let cells = finder.cells(&source("land.tif"), "Cover").unwrap();
        assert_eq!((cells["Wood"].as_slice(), cells["Lake"].as_slice()), ([4.0, 7.0].as_slice(), [5.0].as_slice()));
        assert!(finder.cells(&source("land.tif"), "Other").is_none() && finder.cells(&source("sea.tif"), "Cover").is_none());
    }
}
