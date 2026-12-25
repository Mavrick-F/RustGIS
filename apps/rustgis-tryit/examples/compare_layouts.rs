//! Compares layouts RustGIS imports with the PDFs ArcGIS Pro exported of them:
//! `cargo run -p rustgis-tryit --example compare_layouts -- <pairs.json> <out> --tools <folder> [--all] [<text>]`.
//!
//! `pairs.json` lists cases: `{"project": "a/b.aprx", "layout": "Name", "picture": "a/b.pdf", "good": true}`, paths
//! from its folder. Each project is imported once, by its path; each case's layout is exported as
//! a PDF; `pdfref.py` of the tools' folder draws both PDFs alike and lists their words, and its
//! `score.py` compares the two. `out` gets, for each case, both PDFs' pictures and word lists,
//! `<case>.png` (ArcGIS's drawing, RustGIS's, and in red where they differ), and a line in
//! `scores.jsonl` with the scores, the layers whose data wasn't found and the import's notes.
//! Cases not marked good are left out without `--all`; `<text>` keeps those whose names hold it.
//!
//! The scores say how alike two drawings are, not why they differ: data missing from a public
//! project fails its case too, so look at the pictures.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

type Failed = Box<dyn std::error::Error>;

struct Args {
    pairs: PathBuf,
    out: PathBuf,
    tools: PathBuf,
    all: bool,
    only: Option<String>,
}

fn args() -> Option<Args> {
    let mut plain = Vec::new();
    let (mut tools, mut all) = (None, false);
    let mut given = std::env::args().skip(1);
    while let Some(a) = given.next() {
        match a.as_str() {
            "--tools" => tools = given.next(),
            "--all" => all = true,
            _ => plain.push(a),
        }
    }
    let mut plain = plain.into_iter();
    Some(Args { pairs: plain.next()?.into(), out: plain.next()?.into(), tools: tools?.into(), all, only: plain.next() })
}

/// Runs a script of the tools; its output, whatever its exit status when `any`.
fn python(script: &Path, args: &[&Path], any: bool) -> Result<String, Failed> {
    let ran = Command::new("python3").arg("-I").arg(script).args(args).output()?;
    if !any && !ran.status.success() {
        return Err(format!("{}: {}", script.display(), String::from_utf8_lossy(&ran.stderr)).into());
    }
    Ok(String::from_utf8_lossy(&ran.stdout).into_owned())
}

/// The pictures side by side.
fn beside(pictures: &[&Path], to: &Path) -> Result<(), Failed> {
    let read: Vec<image::RgbImage> = pictures.iter().filter_map(|p| image::open(p).ok()).map(|i| i.to_rgb8()).collect();
    let width = read.iter().map(|i| i.width() + 8).sum::<u32>().max(1);
    let height = read.iter().map(image::RgbImage::height).max().unwrap_or(1);
    let mut all = image::RgbImage::from_pixel(width, height, image::Rgb([90, 90, 90]));
    let mut x = 0;
    for i in &read {
        image::imageops::replace(&mut all, i, i64::from(x), 0);
        x += i.width() + 8;
    }
    all.save(to)?;
    Ok(())
}

/// The layers of the session's maps that have no data to draw.
fn empty_layers(s: &Session) -> Vec<String> {
    let maps = s.project.maps.iter();
    maps.flat_map(|m| {
        m.layers.iter().filter(|l| l.raster.is_none() && l.dataset.features.is_empty()).map(|l| format!("{}/{}", m.name, l.name))
    })
    .collect()
}

fn import(path: &Path) -> Result<(Session, Value), Failed> {
    let mut s = Session::new(Project::default());
    let answer = s.run("project.importArcgis", &json!({"path": path.to_string_lossy()}))?;
    Ok((s, answer))
}

/// One case: exported, drawn and scored.
fn compare(s: &mut Session, layout: &str, reference: &Path, name: &str, a: &Args) -> Result<Value, Failed> {
    let at = |end: &str| a.out.join(format!("{name}{end}"));
    let (pdf, ours, ours_words) = (at(".test.pdf"), at(".test.png"), at(".test.json"));
    let (theirs, theirs_words, diff) = (at(".ref.png"), at(".ref.json"), at(".diff.png"));
    s.run("layout.export", &json!({"layout": layout, "path": pdf.to_string_lossy(), "dpi": 150, "allPages": false}))?;
    let draw = a.tools.join("pdfref.py");
    python(&draw, &[reference, &theirs, &theirs_words], false)?;
    python(&draw, &[&pdf, &ours, &ours_words], false)?;
    let score = a.tools.join("score.py");
    // The page as it is seen, words and all; then its words by their places.
    let whole = python(&score, &[&ours, &theirs, Path::new("--diff"), &diff], true)?;
    let words = python(&score, &[&ours, &theirs, Path::new("--labels-test"), &ours_words, Path::new("--labels-ref"), &theirs_words], true)?;
    beside(&[&theirs, &ours, &diff], &at(".png"))?;
    let read = |t: &str| serde_json::from_str::<Value>(t).unwrap_or_else(|_| json!({"error": t}));
    let (whole, words) = (read(&whole), read(&words));
    Ok(json!({"pixels": whole.get("pixels").unwrap_or(&whole), "words": words.get("labels"), "withoutWords": words.get("pixels")}))
}

fn main() -> Result<(), Failed> {
    let Some(a) = args() else {
        eprintln!("compare_layouts <pairs.json> <out> --tools <folder with pdfref.py and score.py> [--all] [<text>]");
        return Ok(());
    };
    std::fs::create_dir_all(&a.out)?;
    let dir = a.pairs.parent().map(Path::to_path_buf).unwrap_or_default();
    let pairs: Vec<Value> = serde_json::from_slice(&std::fs::read(&a.pairs)?)?;
    // The lines of cases not run again stay.
    let scores = a.out.join("scores.jsonl");
    let mut lines: BTreeMap<String, Value> = std::fs::read_to_string(&scores)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|l| Some((l.get("case")?.as_str()?.to_string(), l)))
        .collect();
    let mut open: Option<(String, Session, Value)> = None;
    for p in &pairs {
        let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or_default();
        let (project, layout, picture) = (text("project"), text("layout"), text("picture"));
        let good = p.get("good").and_then(Value::as_bool).unwrap_or(false);
        let name = Path::new(picture).file_stem().and_then(|n| n.to_str()).unwrap_or("case").to_string();
        if !(good || a.all) || a.only.as_ref().is_some_and(|o| !picture.contains(o.as_str())) {
            continue;
        }
        let start = std::time::Instant::now();
        // A panic is a finding to count, not the end of the run.
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Value, Failed> {
            if open.as_ref().is_none_or(|(of, ..)| of != project) {
                open = None;
                let (s, answer) = import(&dir.join(project))?;
                open = Some((project.to_string(), s, answer));
            }
            let Some((_, s, answer)) = &mut open else { return Err("no project".into()) };
            let mut line = compare(s, layout, &dir.join(picture), &name, &a)?;
            line["empty"] = json!(empty_layers(s));
            line["notes"] = answer.get("notes").cloned().unwrap_or_default();
            Ok(line)
        }));
        let mut line = match got {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => json!({"error": e.to_string()}),
            Err(_) => json!({"error": "a panic"}),
        };
        for (k, v) in [("case", json!(name)), ("project", json!(project)), ("layout", json!(layout)), ("good", json!(good))] {
            line[k] = v;
        }
        line["seconds"] = json!(start.elapsed().as_secs_f64());
        let score = |of: &str, k: &str| line.get(of).and_then(|v| v.get(k)).and_then(Value::as_f64).unwrap_or(f64::NAN);
        println!(
            "{name:50} ink {:.3} detail {:.3} tiles {:.3} words {:.2} placed {:.2} {}",
            score("pixels", "ink"),
            score("pixels", "detail"),
            score("pixels", "tiles"),
            score("words", "present_f1"),
            score("words", "placed"),
            line.get("error").and_then(Value::as_str).unwrap_or_default()
        );
        lines.insert(name, line);
        std::fs::write(&scores, lines.values().map(|l| format!("{l}\n")).collect::<String>())?;
    }
    Ok(())
}
