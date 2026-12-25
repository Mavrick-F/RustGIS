//! Compares this decoder with OpenJPEG's `opj_decompress` (which must be on the path).
//!
//! `against_openjpeg [--reduce all|N] [--windows N] [--time N] [--threads N] <files>`: for each
//! file, every sample of every component at the resolutions asked for; `--windows` also checks
//! that many random windows a resolution against crops of the full decode; `--time` runs both
//! that many times on one thread and prints the medians; `--dump FILE` writes our samples, plane
//! by plane, 8-bit or big-endian 16-bit; `--hash` prints a hash of OpenJPEG's samples.

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use rustgis_jpeg2000::{Control, Decoded, Image, Request, Source};

type Failure = Box<dyn std::error::Error>;

struct Pgx {
    width: usize,
    height: usize,
    data: Vec<i32>,
}

fn pgx(path: &Path) -> Result<Pgx, Failure> {
    let bytes = std::fs::read(path)?;
    let end = bytes.iter().position(|&b| b == b'\n').ok_or("no PGX header")?;
    let header = String::from_utf8_lossy(&bytes[..end]).replace('+', " ").replace("- ", "-").replace('-', " -");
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
    // The bare codestream: given a JP2 file the program also converts colours.
    let data = std::fs::read(file)?;
    let start = data.windows(4).position(|w| w == [0xff, 0x4f, 0xff, 0x51]).ok_or("no codestream")?;
    std::fs::write(dir.join("i.j2k"), &data[start..])?;
    // Three components without a colour transform it takes for YCC, unless read one at a time.
    let image = Image::open(&data)?;
    let alone = image.components().len() == 3 && !mixed(&data[start..]);
    let mut planes = Vec::new();
    for i in 0..if alone { 3 } else { 1 } {
        let mut command = Command::new("opj_decompress");
        command.arg("-i").arg(dir.join("i.j2k")).args(["-r", &reduce.to_string(), "-o"]).arg(dir.join("o.pgx"));
        if alone {
            command.args(["-c", &i.to_string()]);
        }
        let out = command.output()?;
        let before = planes.len();
        for path in ["o.pgx".to_string()].into_iter().chain((0..image.components().len()).map(|i| format!("o_{i}.pgx"))) {
            let path = dir.join(path);
            if path.exists() {
                planes.push(pgx(&path)?);
                std::fs::remove_file(&path)?;
            }
        }
        if planes.len() == before {
            return Err(format!("opj_decompress: {}", String::from_utf8_lossy(&out.stderr).trim()).into());
        }
    }
    Ok(planes)
}

/// Whether the COD segment asks for a colour transform.
fn mixed(codestream: &[u8]) -> bool {
    let mut at = 2;
    while let Some(&[a, b, c, d]) = codestream.get(at..at + 4) {
        if [a, b] == [0xff, 0x52] {
            return codestream.get(at + 8) == Some(&1);
        }
        at += 2 + usize::from(u16::from_be_bytes([c, d]));
    }
    false
}

fn whole(image: &Image, reduce: u8) -> Request {
    Request { width: image.width(), height: image.height(), reduce, ..Request::default() }
}

/// Differences in each plane.
fn differ_by_plane(ours: &Decoded, theirs: &[Pgx]) -> Vec<usize> {
    let count = |(a, b): (&rustgis_jpeg2000::Plane, &Pgx)| a.data.iter().zip(&b.data).filter(|(x, y)| x != y).count();
    ours.planes.iter().zip(theirs).map(count).collect()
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

fn windows(image: &Image, data: &dyn Source, full: &Decoded, reduce: u8, count: u64, control: &Control) -> Result<usize, Failure> {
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
            let at = |v: u32, d: u32| v.div_ceil(d).div_ceil(1 << reduce) as usize;
            let (ox, oy) = image.origin();
            let (x, y) = (at(ox + x, c.dx) - at(ox, c.dx), at(oy + y, c.dy) - at(oy, c.dy));
            p.width == 0
                || (0..p.height as usize).all(|j| {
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

/// FNV-1a over the planes' samples, as `tests/files/expected.txt` has it.
fn fnv(planes: &[Pgx]) -> u64 {
    let bytes = planes.iter().flat_map(|p| &p.data).flat_map(|v| v.to_le_bytes());
    bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn main() -> Result<(), Failure> {
    let mut args = std::env::args().skip(1);
    let (mut dump, mut hash) = (None, false);
    let (mut reduce, mut count, mut times, mut threads) = (Some(0u8), 0, 0, 1);
    let mut files = Vec::new();
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or("a value is missing");
        match a.as_str() {
            "--reduce" => reduce = value()?.parse().ok(),
            "--hash" => hash = true,
            "--dump" => dump = Some(value()?),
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
            if let Some(path) = &dump {
                let wide = image.components().iter().any(|c| c.precision > 8);
                let samples = ours.planes.iter().flat_map(|p| &p.data);
                let bytes: Vec<u8> =
                    if wide { samples.flat_map(|v| (*v as u16).to_be_bytes()).collect() } else { samples.map(|v| *v as u8).collect() };
                std::fs::write(path, bytes)?;
            }
            for n in image.notes().iter().chain(&ours.notes) {
                println!("  note: {n}");
            }
            let theirs = openjpeg(file, r, &dir);
            if hash && let Ok(t) = &theirs {
                println!("{} {r} {:016x}", file.rsplit('/').next().unwrap_or(file), fnv(t));
            }
            let by_plane = theirs.as_ref().map(|t| differ_by_plane(&ours, t)).unwrap_or_default();
            match theirs.map(|t| differ(&ours, &t)) {
                Ok(Ok((0, _))) => {
                    same += 1;
                    println!("{file} /{r}: identical");
                }
                Ok(Ok((n, most))) => println!("{file} /{r}: {n} samples differ, by up to {most} (by component: {by_plane:?})"),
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
