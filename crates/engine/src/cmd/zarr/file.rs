//! A NetCDF or HDF5 file at a web address, read by range as a store's pieces: what it holds is
//! read once a run, then only the parts of it a slice needs.

use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use rustgis_data::raster::{
    netcdf::{Reader, Step},
    zarr,
};

use crate::render::rustgis_tiles::cache::{self, RANGE, Validators};

/// A file whose contents were read: its address, whether anonymously, its reader and its version.
struct Kept {
    url: String,
    anonymous: bool,
    reader: Reader,
    version: Validators,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
const KEPT_FILES: usize = 4;
/// Requests in flight at once.
const AT_ONCE: usize = 8;
/// Rounds of requests a read may take: each reads more of the file, so this only bounds a
/// damaged one's.
const ROUNDS: usize = 4096;

/// What the file holds.
pub(super) fn store(url: &str, anonymous: bool) -> Result<zarr::Store, String> {
    let (mut reader, mut version) = open(url, anonymous);
    let opened = run(url, anonymous, &mut reader, &mut version, Reader::store)?;
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|k| !(k.url == url && k.anonymous == anonymous));
    kept.push(Kept { url: url.to_string(), anonymous, reader, version });
    let excess = kept.len().saturating_sub(KEPT_FILES);
    kept.drain(..excess);
    Ok(opened.store().clone())
}

/// The pieces `keys` name; one there isn't is left out.
pub(super) fn pieces(url: &str, keys: &[String], anonymous: bool) -> Result<HashMap<String, Vec<u8>>, String> {
    let (mut reader, mut version) = open(url, anonymous);
    run(url, anonymous, &mut reader, &mut version, |r| r.pieces(keys))
}

fn open(url: &str, anonymous: bool) -> (Reader, Validators) {
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.iter().find(|k| k.url == url && k.anonymous == anonymous).map(|k| (k.reader.clone(), k.version.clone())).unwrap_or_default()
}

fn run<T>(
    url: &str,
    anonymous: bool,
    reader: &mut Reader,
    version: &mut Validators,
    mut step: impl FnMut(&mut Reader) -> rustgis_data::Result<Step<T>>,
) -> Result<T, String> {
    let said = |e: &str| crate::sources::message_with_address(url, e);
    for _ in 0..ROUNDS {
        rustgis_data::progress::check().map_err(|e| e.to_string())?;
        match step(reader).map_err(|e| said(&e.to_string()))? {
            Step::Ready(v) => return Ok(v),
            Step::Need(ranges) => {
                for (at, asked, got) in fetch(url, anonymous, &ranges).map_err(|e| said(&e))? {
                    if !version.same_file(&got.validators) {
                        KEPT.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| k.url != url);
                        return Err(said("the file changed on its server since it was opened: add it again"));
                    }
                    version.learn(got.validators);
                    reader.give(at, got.bytes, asked, version.length);
                }
            }
        }
    }
    Err(said("the file takes too many requests to read"))
}

/// The bytes of each range: where from, how many were asked for, and the answer.
fn fetch(url: &str, anonymous: bool, ranges: &[(u64, u64)]) -> Result<Vec<(u64, u64, cache::Fetched)>, String> {
    let next = AtomicUsize::new(0);
    let out = Mutex::new(Vec::new());
    let failed: Mutex<Option<String>> = Mutex::new(None);
    let capture = rustgis_data::diagnostics::Capture::current();
    let still = cache::current_still();
    let ceiling = cache::ceiling_for(url);
    let work = || {
        cache::with_optional_still(still.clone(), || {
            let _scope = capture.enter();
            while let Some(&(at, end)) = ranges.get(next.fetch_add(1, Ordering::Relaxed)) {
                if failed.lock().is_ok_and(|f| f.is_some()) {
                    break;
                }
                let len = end.saturating_sub(at);
                let target = crate::service_logins::fetch_url(anonymous, &format!("{url}{RANGE}{at}-{}", end.saturating_sub(1)));
                let max = usize::try_from(len).unwrap_or(usize::MAX).min(cache::MAX_DOWNLOAD);
                match cache::download_blocking_with_origin_within(&target, max, cache::BLOCKING_TIMEOUT, &[], ceiling) {
                    Ok(got) => out.lock().unwrap_or_else(|e| e.into_inner()).push((at, len, got)),
                    Err(e) => drop(failed.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e)),
                }
            }
        })
    };
    std::thread::scope(|scope| {
        // This thread reads too, so one the system refuses costs speed only.
        for _ in 1..AT_ONCE.min(ranges.len()) {
            if std::thread::Builder::new().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        work();
    });
    match failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(e) => Err(e),
        None => Ok(out.into_inner().unwrap_or_else(|e| e.into_inner())),
    }
}
