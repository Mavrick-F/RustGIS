//! Compares this decoder with OpenJPEG's `opj_decompress` (which must be on the path).
//!
//! `against_openjpeg [--reduce all|N] [--windows N] [--time N] [--threads N] <files>`: for each
//! file, every sample of every component at the resolutions asked for; `--windows` also checks
//! that many random windows a resolution against crops of the full decode; `--time` runs both
//! that many times on one thread and prints the medians.

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use rustgis_jpeg2000::{Control, Decoded, Image, Request};

type Failure = Box<dyn std::error::Error>;

struct Pgx {
    width: usize,
    height: usize,
    data: Vec<i32>,
}

fn pgx(path: &Path) -> Result<Pgx, Failure> {
    let bytes = std::fs::read(path)?;
    let end = bytes.iter().position(|&b| b == b'\n').ok_or("no PGX header")?;
    let header = String::from_utf8_lossy(&bytes[..end]).replace('+', " ").replace('-', " -");
    let fields: Vec<&str> = header.split_whitespace().collect();
    let [_, _, depth, width, height] = fields[..] else { return Err(header.clone().into()) };
    let signed = depth.starts_with('-');
    let bits: u32 = depth.trim_start_matches('-').parse()?;
    let size = if bits <= 8 {
        1
    } else if bits <= 16 {
        2
    } else {
        4
    };
    let data = bytes[end + 1..]
        .chunks_exact(size)
        .map(|c| {
            let v = c.iter().fold(0u32, |v, &b| (v << 8) | u32::from(b));
            let shift = 32 - 8 * size as u32;
            if signed { ((v << shift) as i32) >> shift } else { v as i32 }
        })
        .collect();
    Ok(Pgx { width: width.parse()?, height: height.parse()?, data })
}

fn openjpeg(file: &str, reduce: u8, dir: &Path) -> Result<Vec<Pgx>, Failure> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let out = Command::new("opj_decompress").args(["-i", file, "-r", &reduce.to_string(), "-o"]).arg(dir.join("o.pgx")).output()?;
    let mut planes = Vec::new();
    for i in 0.. {
        let path = dir.join(format!("o_{i}.pgx"));
        let path = if i == 0 && !path.exists() { dir.join("o.pgx") } else { path };
        if !path.exists() || (i > 0 && path.ends_with("o.pgx")) {
            break;
        }
        planes.push(pgx(&path)?);
    }
    if planes.is_empty() {
        return Err(format!("opj_decompress: {}", String::from_utf8_lossy(&out.stderr).trim()).into());
    }
    Ok(planes)
}

fn whole(image: &Image, reduce: u8) -> Request {
    Request { width: image.width(), height: image.height(), reduce, ..Request::default() }
}

/// Differences and the largest one.
fn differ(ours: &Decoded, theirs: &[Pgx]) -> Result<(usize, u32), String> {
    if ours.planes.len() != theirs.len() {
        return Err(format!("{} planes, theirs {}", ours.planes.len(), theirs.len()));
    }
    let (mut count, mut most) = (0, 0);
    for (a, b) in ours.planes.iter().zip(theirs) {
        if (a.width as usize, a.height as usize) != (b.width, b.height) {
            return Err(format!("{}x{}, theirs {}x{}", a.width, a.height, b.width, b.height));
        }
        for (x, y) in a.data.iter().zip(&b.data) {
            if x != y {
                count += 1;
                most = most.max(x.abs_diff(*y));
            }
        }
    }
    Ok((count, most))
}

fn windows(image: &Image, data: &Vec<u8>, full: &Decoded, reduce: u8, count: u64, control: &Control) -> Result<usize, Failure> {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ u64::from(reduce);
    let mut next = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as u32 % n.max(1)
    };
    let mut wrong = 0;
    for i in 0..count {
        let (w, h) = (image.width(), image.height());
        let most = if i % 3 == 0 { 40 } else { 700 };
        let (x, y) = (next(w), next(h));
        let request = Request { x, y, width: 1 + next(most), height: 1 + next(most), reduce, ..Request::default() };
        let part = image.decode(data, &request, control)?;
        let same = part.planes.iter().zip(&full.planes).zip(image.components()).all(|((p, f), c)| {
            // Every offset here is for images whose origin is 0; others are checked by size only.
            let at = |v: u32, d: u32| v.div_ceil(d).div_ceil(1 << reduce) as usize;
            let (x, y) = (at(x, c.dx), at(y, c.dy));
            (0..p.height as usize).all(|j| {
                let from = (y + j) * f.width as usize + x;
                p.data[j * p.width as usize..][..p.width as usize] == f.data[from..][..p.width as usize]
            })
        });
        if !same {
            println!("  window {request:?} differs");
            wrong += 1;
        }
    }
    Ok(wrong)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn main() -> Result<(), Failure> {
    let mut args = std::env::args().skip(1);
    let (mut reduce, mut count, mut times, mut threads) = (Some(0u8), 0, 0, 1);
    let mut files = Vec::new();
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or("a value is missing");
        match a.as_str() {
            "--reduce" => reduce = value()?.parse().ok(),
            "--windows" => count = value()?.parse()?,
            "--time" => times = value()?.parse()?,
            "--threads" => threads = value()?.parse()?,
            _ => files.push(a),
        }
    }
    let dir = std::env::temp_dir().join(format!("against-openjpeg-{}", std::process::id()));
    let control = Control { threads, cancel: None };
    let (mut same, mut total) = (0, 0);
    for file in &files {
        let data = std::fs::read(file)?;
        let image = match Image::open(&data) {
            Ok(i) => i,
            Err(e) => {
                total += 1;
                println!("{file}: {e}");
                continue;
            }
        };
        let list: Vec<u8> = reduce.map_or_else(|| (0..=image.levels()).collect(), |r| vec![r]);
        for r in list {
            total += 1;
            let ours = match image.decode(&data, &whole(&image, r), &control) {
                Ok(d) => d,
                Err(e) => {
                    println!("{file} /{r}: {e}");
                    continue;
                }
            };
            for n in image.notes().iter().chain(&ours.notes) {
                println!("  note: {n}");
            }
            match openjpeg(file, r, &dir).map(|t| differ(&ours, &t)) {
                Ok(Ok((0, _))) => {
                    same += 1;
                    println!("{file} /{r}: identical");
                }
                Ok(Ok((n, most))) => println!("{file} /{r}: {n} samples differ, by up to {most}"),
                Ok(Err(e)) => println!("{file} /{r}: {e}"),
                Err(e) => println!("{file} /{r}: {e}"),
            }
            if count > 0 {
                let wrong = windows(&image, &data, &ours, r, count, &control)?;
                println!("  {} of {count} windows match the full decode", count as usize - wrong);
            }
        }
        if times > 0 {
            let r = reduce.unwrap_or(0);
            let (mut us, mut them) = (Vec::new(), Vec::new());
            for _ in 0..times {
                let t = Instant::now();
                let image = Image::open(&data)?;
                image.decode(&data, &whole(&image, r), &control)?;
                us.push(t.elapsed().as_secs_f64());
                let out = Command::new("opj_decompress")
                    .args(["-i", file, "-r", &r.to_string(), "-o"])
                    .arg(dir.join("t.pgx"))
                    .env("OPJ_NUM_THREADS", threads.to_string())
                    .output()?;
                // The library's own time, without writing the result.
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                let ms = text.split("decode time:").nth(1).and_then(|t| t.split_whitespace().next());
                them.push(ms.ok_or("opj_decompress gave no time")?.parse::<f64>()? / 1000.0);
            }
            let (us, them) = (median(us), median(them));
            println!("  median of {times}: {us:.3} s, OpenJPEG {them:.3} s, ratio {:.2}", us / them);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    println!("{same} of {total} identical");
    Ok(())
}
