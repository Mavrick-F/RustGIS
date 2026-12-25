//! `project.convertArcgis`: every ArcGIS Pro file of a folder and those below it, or every item of
//! a portal's group, converted to RustGIS projects, with a report of what each lost. It runs as an
//! export: off the window, with progress by file and Cancel, which each file's own import looks at.
//! One file is held at a time.

use serde_json::Value;

use crate::cmd::exports::Work;
use crate::policy::{Effect, Effects};
use crate::{CommandSpec as C, Session};

pub(super) fn command() -> C {
    C::new("project.convertArcgis", "Convert ArcGIS Projects", "Project › Import", |s, p| {
        crate::cmd::exports::write_here(s, p, "project.convertArcgis")
    })
    .roles(&[])
    .effects(Effects::NONE.with(Effect::Reserved).with(Effect::Files).with(Effect::Network))
    .export("Convert ArcGIS Projects", convert_work)
    .view()
    .params(
        r#"{"path"?: "a folder: every ArcGIS Pro file (*.aprx|*.mapx|*.lyrx|*.pagx|*.stylx and packages) in it and the folders below, or one such file", "url"?: "instead of path, an ArcGIS portal's group (its page's address) or one item", "folder": "where the projects go, in folders as the files are (made when missing), each named after its file: roads.lyrx becomes roads.lyrx.rgis", "overwrite"?: "bool: replace what an earlier run wrote there (default: false, which keeps a file already converted)"} → how many were `converted`, `kept` and `failed`, each loss code with its count (`losses`), and the `summary`'s path. Beside each project, <name>.losses.json lists what it lost with each loss code; summary.json and summary.csv list every file. Files that can't be read are listed there with why, and don't stop the others"#,
    )
}

#[cfg(target_arch = "wasm32")]
fn convert_work(_: &Session, _: &Value) -> Result<Work, String> {
    Err("the web app can't read or save folders: convert projects in the desktop app or on the command line".into())
}

#[cfg(not(target_arch = "wasm32"))]
use desktop::convert_work;

#[cfg(not(target_arch = "wasm32"))]
mod desktop {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use rustgis_data::loss::{LossCode, Note, Notes};
    use serde_json::json;

    use super::super::portal;
    use super::*;
    use crate::cmd::exports::Wrote;
    use crate::cmd::{b, ps};
    use crate::project::EXTENSION;

    /// The most files one run converts, folders it looks in below the first, and names it looks at.
    const MAX_FILES: usize = 100_000;
    const MAX_DEPTH: usize = 40;
    const MAX_LOOKED: usize = 5_000_000;
    /// The most characters of an item's title in its file's name.
    const MAX_NAME: usize = 100;

    /// A file or item to convert.
    struct Item {
        /// The file's path, or the item's address.
        from: String,
        web: bool,
        /// The project's path below the folder, without `.rgis`.
        to: PathBuf,
        /// Why it isn't converted, when it is known already (an item of another kind).
        refused: Option<String>,
    }

    /// What became of one.
    #[derive(Default)]
    struct Outcome {
        from: String,
        project: Option<String>,
        /// Converted by an earlier run, and kept.
        kept: bool,
        error: Option<String>,
        layers: usize,
        maps: usize,
        losses: BTreeMap<&'static str, usize>,
    }

    pub(super) fn convert_work(s: &Session, p: &Value) -> Result<Work, String> {
        if s.downloads_files() {
            return Err("the web app can't read or save folders: convert projects in the desktop app or on the command line".into());
        }
        let given = |k: &str| ps(p, k).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let folder = PathBuf::from(given("folder").ok_or("folder is required: where the converted projects go")?);
        let (path, url) = (given("path"), given("url"));
        if path.is_some() == url.is_some() {
            return Err("give path (a folder of ArcGIS Pro files) or url (a portal's group or item)".into());
        }
        let overwrite = b(p, "overwrite").unwrap_or(false);
        Ok(Box::new(move || {
            let mut notes = Notes::new();
            let items = match (path, url) {
                (Some(path), _) => files(Path::new(&path), &folder, &mut notes)?,
                (None, Some(url)) => web_items(&url, &mut notes)?,
                (None, None) => Vec::new(),
            };
            convert(items, &folder, overwrite, notes)
        }))
    }

    /// Whether `path` is named as a file converted here.
    fn converts(path: &Path) -> bool {
        path.to_str().is_some_and(|p| rustgis_map::cim::is_file(p) || super::super::is_package(p))
            || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("stylx"))
    }

    /// The files to convert at `path`: itself, or those in it and below, sorted by path. A link to
    /// a folder isn't followed, and the folder written to isn't looked in.
    fn files(path: &Path, out: &Path, notes: &mut Notes) -> Result<Vec<Item>, String> {
        let item = |file: &Path, to: PathBuf| Item { from: file.to_string_lossy().into_owned(), web: false, to, refused: None };
        let meta = std::fs::metadata(path).map_err(|e| crate::cmd::exports::io_error(&e, path.display()))?;
        if !meta.is_dir() {
            let name = path.file_name().ok_or("path names no file")?;
            return Ok(vec![item(path, PathBuf::from(name))]);
        }
        let out = std::fs::canonicalize(out).ok();
        let (mut found, mut looked, mut unread, mut past) = (Vec::new(), 0usize, 0usize, 0usize);
        let mut folders = vec![(path.to_path_buf(), 0usize)];
        while let Some((dir, depth)) = folders.pop() {
            rustgis_data::progress::check().map_err(|e| e.to_string())?;
            let Ok(entries) = std::fs::read_dir(&dir) else {
                unread += 1;
                continue;
            };
            for entry in entries {
                looked += 1;
                if looked % 1024 == 0 {
                    rustgis_data::progress::check().map_err(|e| e.to_string())?;
                }
                let (Ok(entry), true) = (entry, looked <= MAX_LOOKED) else {
                    unread += 1;
                    break;
                };
                let at = entry.path();
                let Ok(kind) = entry.file_type() else {
                    unread += 1;
                    continue;
                };
                if kind.is_dir() {
                    // (A file geodatabase holds none, and thousands of files.)
                    if at.extension().is_some_and(|e| e.eq_ignore_ascii_case("gdb")) {
                    } else if depth >= MAX_DEPTH {
                        unread += 1;
                    } else if out.is_none() || std::fs::canonicalize(&at).ok() != out {
                        folders.push((at, depth + 1));
                    }
                } else if converts(&at) && (kind.is_file() || at.is_file()) {
                    if found.len() < MAX_FILES {
                        found.push(at);
                    } else {
                        past += 1;
                    }
                }
            }
        }
        if unread > 0 {
            notes.push(Note::loss(LossCode::DroppedArcgisFile, format!("{unread} folders couldn't be looked in")));
        }
        if past > 0 {
            notes.push(Note::loss(LossCode::DroppedArcgisFile, format!("{past} files past the {MAX_FILES} one run converts")));
        }
        found.sort();
        Ok(found.iter().map(|f| item(f, f.strip_prefix(path).unwrap_or(f).to_path_buf())).collect())
    }

    /// The items at a portal's address: a group's, or the one.
    fn web_items(url: &str, notes: &mut Notes) -> Result<Vec<Item>, String> {
        match portal::address(url)? {
            portal::Address::Group { portal: base, id } => {
                let (items, total) = portal::group(&base, &id)?;
                if total > items.len() {
                    let past = total - items.len();
                    notes.push(Note::loss(LossCode::DroppedArcgisFile, format!("{past} items the group doesn't list without a login")));
                }
                Ok(items.iter().filter_map(|i| listed(&base, i)).collect())
            }
            portal::Address::Item { portal: base, id } => {
                Ok(vec![Item { from: portal::item_page(&base, &id), web: true, to: PathBuf::from(id), refused: None }])
            }
            portal::Address::Service(at) | portal::Address::File(at) => {
                let mut end = at.rsplit("/rest/services/").next().unwrap_or(&at).to_string();
                if end == at {
                    end = at.rsplit('/').next().unwrap_or("map").to_string();
                }
                Ok(vec![Item { to: PathBuf::from(plain(&end)), from: at, web: true, refused: None }])
            }
        }
    }

    /// An item as a group lists it.
    fn listed(base: &str, item: &Value) -> Option<Item> {
        let of = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or_default();
        let id = of("id");
        if !matches!(portal::address(id), Ok(portal::Address::Item { .. })) {
            return None;
        }
        let (title, kind) = (plain(of("title")), of("type"));
        // The id's start tells items of one title apart.
        let to = PathBuf::from(format!("{title} {}", id.get(..8).unwrap_or(id)).trim());
        let refused = (!portal::ITEM_TYPES.contains(&kind))
            .then(|| format!("an item of the kind {:?} holds no map RustGIS imports", kind.chars().take(60).collect::<String>()));
        Some(Item { from: portal::item_page(base, id), web: true, to, refused })
    }

    /// `title` as a file's name: letters, digits, spaces and `-_.`, each other character a `_`.
    fn plain(title: &str) -> String {
        let name: String = title.chars().take(MAX_NAME).map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' }).collect();
        name.trim_matches([' ', '.']).to_string()
    }

    /// `path` with `ending` after its whole name.
    fn with_ending(path: &Path, ending: &str) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push(ending);
        PathBuf::from(name)
    }

    fn write(path: &Path, text: &str) -> Result<(), String> {
        rustgis_data::io::write_atomic(path, text.as_bytes()).map_err(|e| crate::cmd::exports::io_error(&e, path.display()))
    }

    /// Converts each, writes the summary and says it. One that fails is told of and passed; one
    /// that can't be written stops the run, as the next couldn't either. A run stopped keeps what
    /// it converted, and one after it goes on from there.
    fn convert(items: Vec<Item>, folder: &Path, overwrite: bool, mut notes: Notes) -> Result<Wrote, String> {
        if items.is_empty() {
            return Err("no ArcGIS Pro files or items there to convert".into());
        }
        std::fs::create_dir_all(folder).map_err(|e| crate::cmd::exports::io_error(&e, folder.display()))?;
        rustgis_data::progress::begin(items.len());
        let mut done = Vec::with_capacity(items.len());
        for item in items {
            rustgis_data::progress::check().map_err(|e| e.to_string())?;
            // (Its import counts its own layers: only whether it is stopped goes through.)
            done.push(rustgis_data::progress::without_counting(|| one(item, folder, overwrite))?);
            rustgis_data::progress::step(1).map_err(|e| e.to_string())?;
        }
        let mut losses: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
        for (code, n) in done.iter().flat_map(|o| &o.losses) {
            let sum = losses.entry(code).or_default();
            *sum = (sum.0.saturating_add(*n), sum.1 + 1);
        }
        let failed = done.iter().filter(|o| o.error.is_some()).count();
        let kept = done.iter().filter(|o| o.kept).count();
        let converted = done.len() - failed - kept;
        let codes: BTreeMap<_, _> = losses.iter().map(|(code, (n, _))| (*code, *n)).collect();
        let summary = folder.join("summary.json");
        let listed: Vec<Value> = done.iter().map(Outcome::json).collect();
        let whole = json!({"files": done.len(), "converted": converted, "kept": kept, "failed": failed, "losses": codes, "items": listed});
        write(&summary, &serde_json::to_string_pretty(&whole).map_err(|e| e.to_string())?)?;
        write(&folder.join("summary.csv"), &csv(&done))?;
        if failed > 0 {
            notes.push(Note::loss(
                LossCode::DroppedArcgisFile,
                format!("{failed} of {} couldn't be converted: summary.json says why", done.len()),
            ));
        }
        for (id, (n, files)) in &losses {
            if let Some(code) = LossCode::ALL.iter().find(|c| c.spec().id == *id) {
                notes.push(Note::loss(*code, format!("{n} in {files} of the projects converted: each one's .losses.json says what")));
            }
        }
        notes.push(Note::plain(format!("Converted {converted} ArcGIS files to {}", folder.display())));
        let answer = json!({"converted": converted, "kept": kept, "failed": failed, "losses": codes, "folder": folder, "summary": summary});
        Ok(Wrote {
            answer,
            notes,
            diagnostics: Vec::new(),
            refused_notes: Notes::new(),
            written_path: Some(folder.to_string_lossy().into_owned()),
            download: None,
            then: None,
            owner: None,
            crs_used: Vec::new(),
            crs_converted: Vec::new(),
        })
    }

    impl Outcome {
        fn json(&self) -> Value {
            let mut v = json!({"from": self.from, "layers": self.layers, "maps": self.maps, "losses": self.losses});
            if let Some(o) = v.as_object_mut() {
                if self.kept {
                    o.insert("kept".into(), json!(true));
                }
                for (k, t) in [("project", &self.project), ("error", &self.error)] {
                    if let Some(t) = t {
                        o.insert(k.into(), json!(t));
                    }
                }
            }
            v
        }
    }

    /// A line for each loss code of each file, one for a file that lost nothing or failed.
    fn csv(done: &[Outcome]) -> String {
        // A cell a spreadsheet would read as a formula is quoted as text.
        let cell = |t: &str| {
            let t = if t.starts_with(['=', '+', '-', '@']) { format!("'{t}") } else { t.to_string() };
            format!("\"{}\"", t.replace('"', "\"\"").replace(['\r', '\n'], " "))
        };
        let mut out = String::from("from,project,result,layers,loss,count\n");
        for o in done {
            let result = match &o.error {
                Some(e) => e.as_str(),
                None if o.kept => "kept",
                None => "converted",
            };
            let start = format!("{},{},{},{}", cell(&o.from), cell(o.project.as_deref().unwrap_or_default()), cell(result), o.layers);
            if o.losses.is_empty() {
                out.push_str(&format!("{start},,\n"));
            }
            for (code, n) in &o.losses {
                out.push_str(&format!("{start},{code},{n}\n"));
            }
        }
        out
    }

    /// Converts one: an error only where the folder can't be written or the run was stopped.
    fn one(item: Item, folder: &Path, overwrite: bool) -> Result<Outcome, String> {
        let mut o = Outcome { from: item.from.clone(), error: item.refused, ..Outcome::default() };
        if o.error.is_some() {
            return Ok(o);
        }
        let to = folder.join(&item.to);
        let project = with_ending(&to, &format!(".{EXTENSION}"));
        // (Its report is written last: a run stopped between them converts it again.)
        let report_at = with_ending(&to, ".losses.json");
        if !overwrite && project.is_file() && report_at.is_file() {
            (o.kept, o.project) = (true, Some(project.to_string_lossy().into_owned()));
            return Ok(o);
        }
        let mut s = Session::new(crate::Project::default());
        let style = !item.web && item.from.to_ascii_lowercase().ends_with(".stylx");
        let empty = s.project.maps.len();
        let ran = if style {
            s.run("style.addArcgis", &json!({"path": item.from}))
        } else {
            s.run("project.importArcgis", &json!({if item.web { "url" } else { "path" }: item.from}))
        };
        // Stopped: not this file's failure.
        rustgis_data::progress::check().map_err(|e| e.to_string())?;
        let answer = match ran {
            Ok(answer) => answer,
            Err(e) => {
                o.error = Some(e);
                return Ok(o);
            }
        };
        // The map a new project starts with, now that it has the file's.
        if !style && s.project.maps.len() > empty && s.project.maps.iter().take(empty).all(|m| m.layers.is_empty()) {
            s.project.maps.drain(..empty);
            s.project.active_map = s.project.active_map.saturating_sub(empty);
        }
        o.maps = if style { 0 } else { s.project.maps.len() };
        o.layers = s.project.maps.iter().map(|m| m.layers.len()).sum();
        let notes = answer.get("notes").and_then(Value::as_array).cloned().unwrap_or_default();
        for n in &notes {
            let code = n.get("loss").and_then(Value::as_str).and_then(|id| LossCode::ALL.iter().find(|c| c.spec().id == id));
            if let Some(code) = code {
                let count = n.get("count").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(1);
                let sum = o.losses.entry(code.spec().id).or_default();
                *sum = sum.saturating_add(count);
            }
        }
        // What reading the layers' data lost, which the file's own notes don't say.
        let mut data: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut reading = Vec::new();
        let mut said = |s: &mut Session, o: &Outcome| {
            for n in s.take_said(item.from.clone().into()) {
                if let Some(id) = n.loss().map(|c| c.spec().id).filter(|id| !o.losses.contains_key(id)) {
                    *data.entry(id).or_default() += 1;
                    reading.push(json!({"loss": id, "text": n.text.to_string()}));
                }
            }
        };
        said(&mut s, &o);
        if let Some(parent) = project.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::cmd::exports::io_error(&e, parent.display()))?;
        }
        s.run("project.saveAs", &json!({"path": project.to_string_lossy()}))?;
        said(&mut s, &o);
        for (id, n) in &data {
            *o.losses.entry(id).or_default() += n;
        }
        let report = json!({
            "from": o.from,
            "project": project,
            "maps": s.project.maps.iter().map(|m| &m.name).collect::<Vec<_>>(),
            "layers": o.layers,
            "losses": o.losses,
            "reading": reading,
            "notes": notes,
        });
        write(&report_at, &serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?)?;
        o.project = Some(project.to_string_lossy().into_owned());
        Ok(o)
    }
}
