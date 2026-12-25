//! Counts the round trips and bytes a remote file would take: serves a local one only by the
//! ranges asked for.
//!
//! `round_trips <files>`: for each, opening it, then the whole image at the lowest resolution,
//! and (from a fresh start) a 512 pixel window at full resolution near the middle and the end.

use std::borrow::Cow;
use std::ops::Range;

use rustgis_jpeg2000::{Control, Error, Image, Request, Source};

type Failure = Box<dyn std::error::Error>;

struct Remote {
    file: Vec<u8>,
    /// Sorted and apart.
    held: Vec<Range<u64>>,
    trips: usize,
    bytes: u64,
}

impl Remote {
    fn new(file: Vec<u8>) -> Self {
        Self { file, held: Vec::new(), trips: 0, bytes: 0 }
    }

    /// One round trip.
    fn fetch(&mut self, ranges: impl IntoIterator<Item = Range<u64>>) {
        let before: u64 = self.held.iter().map(|r| r.end - r.start).sum();
        let end = self.file.len() as u64;
        self.held.extend(ranges.into_iter().map(|r| r.start..r.end.min(end)));
        self.held.sort_by_key(|r| r.start);
        let mut out: Vec<Range<u64>> = Vec::new();
        for r in self.held.drain(..) {
            match out.last_mut() {
                Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
                _ => out.push(r),
            }
        }
        self.held = out;
        let after: u64 = self.held.iter().map(|r| r.end - r.start).sum();
        if after > before {
            self.trips += 1;
        }
        self.bytes += after - before;
    }
}

impl Source for Remote {
    fn len(&self) -> Option<u64> {
        Some(self.file.len() as u64)
    }

    fn read(&self, at: u64, len: usize) -> Result<Cow<'_, [u8]>, Error> {
        let end = at + len as u64;
        if end > self.file.len() as u64 {
            return Err(Error::Truncated { at });
        }
        let i = self.held.partition_point(|r| r.end <= at);
        match self.held.get(i) {
            Some(r) if r.start <= at && r.end >= end => Ok(Cow::Borrowed(&self.file[at as usize..end as usize])),
            Some(r) if r.start <= at => Err(Error::Missing { at: r.end, len: end - r.end }),
            _ if len == 0 => Ok(Cow::Borrowed(&[])),
            _ => Err(Error::Missing { at, len: len as u64 }),
        }
    }
}

fn open(remote: &mut Remote) -> Result<Image, Failure> {
    loop {
        match Image::open(remote) {
            Err(Error::Missing { at, len }) => remote.fetch(Some(at..at + len)),
            other => return Ok(other?),
        }
    }
}

fn read(remote: &mut Remote, image: &Image, request: &Request) -> Result<(), Failure> {
    loop {
        let need = image.probe(remote, request)?;
        remote.fetch(need.ranges);
        if need.complete {
            break;
        }
    }
    let control = Control { threads: 2, cancel: None };
    let got = image.decode(remote, request, &control)?;
    if got != image.decode(&remote.file, request, &control)? {
        return Err("the window differs from the local file's".into());
    }
    Ok(())
}

fn main() -> Result<(), Failure> {
    for file in std::env::args().skip(1) {
        let mut remote = Remote::new(std::fs::read(&file)?);
        let size = remote.file.len() as u64;
        let share = |bytes: u64| 100.0 * bytes as f64 / size as f64;
        println!("{file}: {size} bytes");
        let image = open(&mut remote)?;
        println!("  open: {} trips, {} bytes", remote.trips, remote.bytes);
        let (w, h) = (image.width(), image.height());
        (remote.trips, remote.bytes) = (0, 0);
        let whole = Request { width: w, height: h, reduce: image.levels(), ..Request::default() };
        read(&mut remote, &image, &whole)?;
        println!("  overview: {} trips, {} bytes ({:.2} %)", remote.trips, remote.bytes, share(remote.bytes));
        let saved = image.save_index();
        println!("  index saved: {:?} bytes", saved.as_ref().map(Vec::len));
        if let Some(saved) = saved {
            let mut remote = Remote::new(remote.file.clone());
            let again = open(&mut remote)?;
            again.restore_index(&saved)?;
            (remote.trips, remote.bytes) = (0, 0);
            read(&mut remote, &again, &whole)?;
            println!("  overview, index restored: {} trips, {} bytes", remote.trips, remote.bytes);
        }
        for (name, x, y) in [("middle", w / 2, h / 2), ("end", w - 700, h - 700), ("start", 300, 300)] {
            let mut remote = Remote::new(remote.file.clone());
            let fresh = open(&mut remote)?;
            (remote.trips, remote.bytes) = (0, 0);
            let window = Request { x, y, width: 512, height: 512, ..Request::default() };
            read(&mut remote, &fresh, &window)?;
            println!("  window, {name}: {} trips, {} bytes ({:.2} %)", remote.trips, remote.bytes, share(remote.bytes));
        }
    }
    Ok(())
}
