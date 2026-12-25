//! Opens every ArcGIS file under a folder as the try-it page does, and writes what each gave as a
//! line of JSON, with its picture beside it when a folder for them is named:
//! `cargo run -p rustgis-tryit --example open_all -- <folder> <out.jsonl> [<pictures>]`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for path in entries.flatten().map(|e| e.path()) {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        if path.is_dir() {
            files(&path, out);
        } else if ["lyrx", "mapx", "aprx", "pagx", "stylx", "lpkx", "mpkx", "ppkx"].contains(&ext.as_str()) {
            out.push(path);
        }
    }
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(dir), Some(out)) = (args.next(), args.next()) else {
        eprintln!("open_all <folder> <out.jsonl> [<pictures>]");
        return Ok(());
    };
    let pictures = args.next();
    if let Some(p) = &pictures {
        std::fs::create_dir_all(p)?;
    }
    let mut found = Vec::new();
    files(Path::new(&dir), &mut found);
    found.sort();
    let mut out = std::fs::File::create(out)?;
    for path in found {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let bytes = std::fs::read(&path)?;
        let start = std::time::Instant::now();
        // A panic is a finding to count, not the end of the run.
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut opened = rustgis_tryit::open(&name, &bytes)?;
            let png = opened.draw(800.0, 600.0, 96.0);
            Ok::<_, String>((opened.answer, png))
        }));
        let seconds = start.elapsed().as_secs_f64();
        let line = match got {
            Err(_) => json!({"file": path, "seconds": seconds, "panic": true}),
            Ok(Err(e)) => json!({"file": path, "seconds": seconds, "error": e}),
            Ok(Ok((answer, png))) => {
                let drawn = png.as_ref().err().cloned();
                if let (Some(dir), Ok(png)) = (&pictures, &png) {
                    std::fs::write(Path::new(dir).join(format!("{name}.png")), png)?;
                }
                json!({"file": path, "seconds": seconds, "answer": answer, "drawError": drawn})
            }
        };
        writeln!(out, "{line}")?;
    }
    Ok(())
}
