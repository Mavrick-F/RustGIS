//! The other files a NetCDF or HDF5 file has parts in: its links, the pieces of its virtual
//! datasets, values kept outside it. Their names come from the file, which may be anyone's, so only
//! files in its own folder or below it are opened: no absolute path, no `..`, no address, nothing a
//! symbolic link leads out to, nothing but a regular file, and only so many of them. Each one refused
//! is said.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rustgis_hdf::netcdf::Files;
use rustgis_hdf::{Error, Result, Source};

use crate::DataError;
use crate::raster::jp2::OpenFile;

/// The most other files one read opens (each holds a file handle until it ends).
const MOST_FILES: usize = 256;
/// The most different names looked up.
const MOST_NAMES: usize = 4096;
/// The largest one opened. They are read by range, never whole.
const MOST_BYTES: u64 = 64 << 30;
/// The longest name looked up.
const MOST_NAME: usize = 1024;

pub(super) struct Beside {
    /// The folder of the file being read; `None` when it can't be told.
    folder: Option<PathBuf>,
    /// The files opened, in the order they were: a place in it is filled once.
    opened: Vec<OnceLock<OpenFile>>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// Where each name's file is in [`Beside::opened`], or why there is none (`None`: not there).
    names: HashMap<String, std::result::Result<usize, Option<String>>>,
    files: usize,
    /// The refusals not yet said, and the first of all.
    refused: Vec<String>,
    first: Option<String>,
}

impl Beside {
    pub fn new(path: &Path) -> Beside {
        let folder = path.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p });
        Beside {
            folder: folder.and_then(|p| p.canonicalize().ok()),
            opened: (0..MOST_FILES).map(|_| OnceLock::new()).collect(),
            seen: Mutex::default(),
        }
    }

    /// Whether the file named another one.
    pub fn asked(&self) -> bool {
        !self.seen.lock().unwrap_or_else(|e| e.into_inner()).names.is_empty()
    }

    /// The refusals since they were last taken.
    pub fn take_refusals(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap_or_else(|e| e.into_inner()).refused)
    }

    /// The error `e` of a read. After a refusal it isn't one for GDAL, which would open the file refused.
    pub fn refused_or(&self, e: Error) -> DataError {
        let first = self.seen.lock().unwrap_or_else(|e| e.into_inner()).first.clone();
        match (e, first) {
            (Error::Unsupported(why), Some(refused)) => super::bad(format!("{why}: {refused}")),
            (e, _) => super::fail(e),
        }
    }

    /// The file `name` leads to, `None` when there is none, or why it isn't opened.
    fn find(&self, name: &str) -> std::result::Result<Option<OpenFile>, String> {
        if name.len() > MOST_NAME {
            return Err("its name is too long".into());
        }
        // A drive, an address and Windows' own separator are no part of a name here, whatever the system.
        if name.contains([':', '\\', '\0']) {
            return Err("only a file in the same folder or below it is opened".into());
        }
        let relative = Path::new(name);
        if name.is_empty() || !relative.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
            return Err("only a file in the same folder or below it is opened".into());
        }
        let Some(folder) = &self.folder else { return Err("the file's own folder can't be read".into()) };
        // Where it is once every symbolic link is followed.
        let place = match folder.join(relative).canonicalize() {
            Ok(place) => place,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("it can't be read ({e})")),
        };
        if !place.starts_with(folder) {
            return Err("a symbolic link leads out of the file's folder".into());
        }
        // Looked at before it is opened: opening a named pipe would wait on it.
        let regular = |m: &std::fs::Metadata| m.is_file();
        if !std::fs::symlink_metadata(&place).is_ok_and(|m| regular(&m)) {
            return Err("it isn't a regular file".into());
        }
        let file = crate::provenance::open(&place).map_err(|e| format!("it can't be read ({e})"))?;
        match file.metadata() {
            Ok(m) if regular(&m) && m.len() <= MOST_BYTES => {}
            Ok(m) if regular(&m) => return Err(format!("it is larger than {} GB", MOST_BYTES >> 30)),
            _ => return Err("it isn't a regular file".into()),
        }
        OpenFile::new(file).map(Some).map_err(|e| format!("it can't be read ({e})"))
    }
}

impl Files for Beside {
    fn open(&self, name: &str) -> Result<Option<&dyn Source>> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let known = seen.names.get(name).cloned();
        let found = match known {
            Some(found) => found,
            None if seen.names.len() >= MOST_NAMES => return Err(Error::TooLarge(format!("it names over {MOST_NAMES} other files"))),
            None => {
                let found = match self.find(name) {
                    Ok(None) => Err(None),
                    Ok(Some(_)) if seen.files >= MOST_FILES => Err(Some(format!("over {MOST_FILES} other files are needed at once"))),
                    Ok(Some(file)) => {
                        let at = seen.files;
                        seen.files += 1;
                        if let Some(place) = self.opened.get(at) {
                            let _ = place.set(file);
                        }
                        Ok(at)
                    }
                    Err(why) => Err(Some(why)),
                };
                seen.names.insert(name.to_string(), found.clone());
                found
            }
        };
        match found {
            Ok(at) => Ok(self.opened.get(at).and_then(OnceLock::get).map(|f| f as &dyn Source)),
            Err(None) => Ok(None),
            Err(Some(why)) => {
                let shown: String = name.chars().take(120).filter(|c| !c.is_control()).collect();
                let refused = format!("the file \"{shown}\" it takes values from isn't read: {why}");
                if !seen.refused.contains(&refused) {
                    seen.refused.push(refused.clone());
                }
                seen.first.get_or_insert(refused);
                Ok(None)
            }
        }
    }
}
