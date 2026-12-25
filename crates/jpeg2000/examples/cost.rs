//! The time and memory one decode takes, the file staying on disk (Linux).
//!
//! `cost <file> [x y width height reduce [threads]]`: the whole image without a window. Prints the
//! wall clock, the processor time and the process's peak memory.

use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::time::Instant;

use rustgis_jpeg2000::{Control, Error, Image, Request, Source};

struct Disk(Mutex<File>, u64);

impl Source for Disk {
    fn len(&self) -> Option<u64> {
        Some(self.1)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>, Error> {
        let cut = || Error::Truncated { at };
        if at.checked_add(len as u64).is_none_or(|end| end > self.1) {
            return Err(cut());
        }
        let mut file = self.0.lock().map_err(|_| cut())?;
        let mut out = vec![0; len];
        file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut out)).map_err(|_| cut())?;
        Ok(Cow::Owned(out))
    }
}

/// Seconds of processor time so far, by the kernel's 100 ticks a second.
fn processor() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let fields: Vec<&str> = stat.rsplit(')').next()?.split_whitespace().collect();
    Some((fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?) / 100.0)
}

fn peak() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM"))?;
    Some(line.split_whitespace().nth(1)?.parse::<f64>().ok()? / 1024.0)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("which file?")?;
    let numbers: Vec<u32> = args.map(|a| a.parse()).collect::<Result<_, _>>()?;
    let get = |i: usize, or: u32| numbers.get(i).copied().unwrap_or(or);
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let src = Disk(Mutex::new(file), len);
    let start = Instant::now();
    let image = Image::open(&src)?;
    let request = Request {
        x: get(0, 0),
        y: get(1, 0),
        width: get(2, image.width()),
        height: get(3, image.height()),
        reduce: u8::try_from(get(4, 0))?,
        ..Request::default()
    };
    let before = peak().unwrap_or(0.0);
    let out = image.decode(&src, &request, &Control { threads: get(5, 1) as usize, cancel: None })?;
    let samples: usize = out.planes.iter().map(|p| p.data.len()).sum();
    println!(
        "{samples} samples: {:.3} s, {:.2} s of processor time, peak memory {:.1} MB ({before:.1} MB before, {:.1} MB of samples)",
        start.elapsed().as_secs_f64(),
        processor().unwrap_or(0.0),
        peak().unwrap_or(0.0),
        samples as f64 * 4.0 / 1048576.0
    );
    Ok(())
}
