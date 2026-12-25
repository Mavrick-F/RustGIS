//! Writes the sample files' answer keys, from what the C programs printed:
//! `answers ppm <reduce>=<file.ppm>…` (opj_decompress) or `answers cdl <variable> <rows> <cols> <fill>` (ncdump on stdin).

use std::io::{BufRead, Read};

const BLOCK: usize = 512;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = serde_json::Map::new();
    if args[0] == "ppm" {
        let mut blocks = serde_json::Map::new();
        for a in &args[1..] {
            let (r, file) = a.split_once('=').unwrap();
            let data = std::fs::read(file).unwrap();
            let mut at = 0;
            let mut words = Vec::new();
            while words.len() < 4 {
                let end = at + data[at..].iter().position(|b| b.is_ascii_whitespace()).unwrap();
                let w = String::from_utf8_lossy(&data[at..end]).to_string();
                if w.starts_with('#') {
                    at += data[at..].iter().position(|b| *b == b'\n').unwrap() + 1;
                    continue;
                }
                at = end + 1;
                words.push(w);
            }
            let (w, h): (usize, usize) = (words[1].parse().unwrap(), words[2].parse().unwrap());
            let px = &data[at..];
            assert_eq!((words[0].as_str(), px.len()), ("P6", w * h * 3));
            for by in 0..h.div_ceil(BLOCK) {
                for bx in 0..w.div_ceil(BLOCK) {
                    let rows = by * BLOCK..h.min((by + 1) * BLOCK);
                    let cols = bx * BLOCK..w.min((bx + 1) * BLOCK);
                    let v = (0..3).flat_map(|b| {
                        let cols = cols.clone();
                        rows.clone().flat_map(move |y| cols.clone().map(move |x| u32::from(px[(y * w + x) * 3 + b])))
                    });
                    blocks.insert(format!("{r}/{bx}/{by}"), try_readers::hash(v).into());
                }
            }
        }
        out.insert("blocks".into(), blocks.into());
    } else {
        let n = args[2].parse::<usize>().unwrap() * args[3].parse::<usize>().unwrap();
        let fill: f32 = args[4].parse().unwrap();
        let mut input = std::io::stdin().lock();
        let start = format!(" {} =", args[1]);
        let mut line = Vec::new();
        let mut data = false;
        while input.read_until(b'\n', &mut line).unwrap() > 0 {
            data |= line.starts_with(b"data:");
            if data && line.starts_with(start.as_bytes()) {
                break;
            }
            line.clear();
        }
        let mut text = line[start.len()..].to_vec();
        input.read_to_end(&mut text).unwrap();
        let values: Vec<u32> = text
            .split(|b| b" \n,;}".contains(b))
            .filter(|t| !t.is_empty())
            .map(|t| if t == b"_" { fill } else { std::str::from_utf8(t).unwrap().parse::<f32>().unwrap() }.to_bits())
            .collect();
        assert!(values.len().is_multiple_of(n) && !values.is_empty(), "{} values", values.len());
        let steps: Vec<serde_json::Value> = values.chunks(n).map(|c| try_readers::hash(c.iter().copied()).into()).collect();
        out.insert("variable".into(), args[1].clone().into());
        out.insert("steps".into(), steps.into());
    }
    println!("{}", serde_json::Value::from(out));
}
