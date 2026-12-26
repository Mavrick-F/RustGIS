//! Private folders a large zipped Shapefile is unpacked into once, to be read there in place.
//!
//! They live in `zip-shp` inside the index cache folder ([`index_dir`]), never the system
//! temporary folder, which is in memory on many Linux systems. Each carries an exclusively locked
//! `owner.lock`: dropping the last `ShpSource` read from it (once no layer or Undo step holds one)
//! releases the lock and deletes the folder. What an ended process left is removed at the next
//! start or unpack, under the cache folder's lock; a folder whose owner still runs is left alone.

use super::cache::{Flock, directory_lock, index_dir, index_fallback_dir, lease_file};
use std::fs::OpenOptions;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DIR_PREFIX: &str = "zip-shp-";
const OWNER_LOCK: &str = "owner.lock";
const OWNER_MARKER: &[u8] = b"RustGIS zip-shp workspace v1\n";
const SWEEP_CAP: usize = 4096;
const CHUNK_BYTES: usize = 64 << 10;
/// The most the folder's unpacked copies may hold together; past it a zip is read as on main.
const CACHE_LIMIT: u64 = 8 << 30;

/// Unpacked size from which a zipped Shapefile read in place is unpacked to disk. Across
/// 105,000-record archives, reading from the archive was faster below about 32 MiB (485 ms
/// against 601 ms at 29.1 MiB) and unpacking faster above it (724 ms against 1,003 ms at 47.5 MiB).
pub const UNPACK_ABOVE: u64 = 32 << 20;

/// Why a zipped Shapefile wasn't unpacked.
pub(crate) enum UnpackError {
    /// No room, no usable folder, or a write failed: it is read from the archive instead.
    Fallback(String),
    /// The archive is damaged, a member fails its size or checksum, or it is past a limit.
    Archive(String),
    Cancelled,
}

/// A private folder of unpacked Shapefile parts and the lock that marks its owner as running.
/// The lock is declared first, so it is released before the folder is deleted (Windows needs it).
#[derive(Debug)]
pub struct UnpackWorkspace {
    _lock: Flock,
    dir: tempfile::TempDir,
}

impl UnpackWorkspace {
    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// Where unpacked copies go: `None` when the index cache is in the system temporary folder.
fn unpack_dir() -> Option<PathBuf> {
    let index = index_dir();
    (index != index_fallback_dir()).then(|| index.join("zip-shp"))
}

#[cfg(test)]
thread_local! {
    static TEST_LIMITS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((CACHE_LIMIT, u64::MAX)) };
}

/// Runs `run` with the folder's limit at `cache` bytes and writes failing past `write` bytes.
#[cfg(test)]
pub(crate) fn with_limits<T>(cache: u64, write: u64, run: impl FnOnce() -> T) -> T {
    struct Restore((u64, u64));
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LIMITS.with(|cell| cell.set(self.0));
        }
    }
    let _restore = Restore(TEST_LIMITS.with(|cell| cell.replace((cache, write))));
    run()
}

fn cache_limit() -> u64 {
    #[cfg(test)]
    let limit = TEST_LIMITS.with(|cell| cell.get().0);
    #[cfg(not(test))]
    let limit = CACHE_LIMIT;
    limit
}

fn check_write(written: u64) -> io::Result<()> {
    #[cfg(test)]
    if written > TEST_LIMITS.with(|cell| cell.get().1) {
        return Err(io::Error::new(io::ErrorKind::StorageFull, "disk full (test)"));
    }
    let _ = written;
    Ok(())
}

/// Removes the folders in `root` whose owner ended, and returns what the rest hold in bytes.
/// The caller holds the folder's lock, so no creator is between making a folder and locking it.
fn sweep_locked(root: &Path) -> (usize, u64) {
    let Ok(entries) = std::fs::read_dir(root) else { return (0, 0) };
    let (mut removed, mut held) = (0, 0u64);
    for entry in entries.take(SWEEP_CAP).flatten() {
        // Never follow a link.
        if !entry.file_name().to_string_lossy().starts_with(DIR_PREFIX) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let ended = match lease_file(&path.join(OWNER_LOCK), false) {
            Err(e) => e.kind() == io::ErrorKind::NotFound,
            // The marker is read before the lock is tried: Windows refuses reads of a locked range.
            Ok(mut lock) => {
                let mut marker = [0u8; OWNER_MARKER.len()];
                lock.read_exact(&mut marker).is_ok() && marker.as_slice() == OWNER_MARKER && lock.try_lock().is_ok()
            }
        };
        if ended && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        } else if let Ok(files) = std::fs::read_dir(&path) {
            held = files.take(SWEEP_CAP).flatten().filter_map(|f| f.metadata().ok()).fold(held, |sum, m| sum.saturating_add(m.len()));
        }
    }
    (removed, held)
}

/// Removes the unpacked copies an ended RustGIS left behind, never those of one still running.
pub fn cleanup_abandoned() {
    if let Some(root) = unpack_dir() {
        let _ = cleanup_abandoned_in(&root);
    }
}

/// Removes what ended processes left in `root`, and says how many folders went.
pub(crate) fn cleanup_abandoned_in(root: &Path) -> io::Result<usize> {
    if !root.exists() {
        return Ok(0);
    }
    let directory = directory_lock(root)?;
    Ok(sweep_locked(&directory.root).0)
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30)) } else { format!("{} MiB", bytes.div_ceil(1 << 20)) }
}

/// A new private, locked folder with room for `need` bytes on its disk and within the limit.
fn create_workspace(need: u64) -> Result<Arc<UnpackWorkspace>, UnpackError> {
    let fallback = UnpackError::Fallback;
    let root = unpack_dir().ok_or_else(|| fallback("no cache folder outside the system's temporary folder".to_string()))?;
    let directory = directory_lock(&root).map_err(|e| fallback(format!("cache folder {} can't be used ({e})", root.display())))?;
    let (_, held) = sweep_locked(&directory.root);
    if held.saturating_add(need) > cache_limit() {
        return Err(fallback(format!(
            "unpacked copies would hold {} of a limit of {}",
            size_text(held.saturating_add(need)),
            size_text(cache_limit())
        )));
    }
    if let Some((free, total)) = crate::dirs::disk_space(&directory.root) {
        // Kept free: 5% of the disk, at least 256 MiB and at most 1 GiB.
        let spare = (256u64 << 20).max(total / 20).min(1 << 30);
        if need.saturating_add(spare) > free {
            return Err(fallback(format!("needs {} on a disk with {} free", size_text(need), size_text(free))));
        }
    }
    let failed = |e: io::Error| fallback(format!("cache folder {} can't be written ({e})", directory.root.display()));
    let mut builder = tempfile::Builder::new();
    builder.prefix(DIR_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(&directory.root).map_err(failed)?;
    let mut lock = lease_file(&dir.path().join(OWNER_LOCK), true).map_err(failed)?;
    lock.try_lock().map_err(|e| failed(io::Error::other(e.to_string())))?;
    lock.write_all(OWNER_MARKER).and_then(|()| lock.flush()).map_err(failed)?;
    Ok(Arc::new(UnpackWorkspace { _lock: lock, dir }))
}

/// A zipped Shapefile's parts. They are written under fixed names: no name from the archive
/// becomes a path.
pub(crate) struct UnpackedParts<'a> {
    pub shp: &'a crate::zip::Entry,
    pub dbf: &'a crate::zip::Entry,
    pub shx: Option<&'a crate::zip::Entry>,
    pub prj: Option<&'a crate::zip::Entry>,
    pub cpg: Option<&'a crate::zip::Entry>,
}

/// Unpacks a zipped Shapefile's parts into a new private folder, with the zip's checks: each
/// member within `MAX_ENTRY` and the archive's remaining `budget`, its exact size and checksum,
/// and Cancel between chunks. On any failure the folder is removed before this returns.
pub(crate) fn unpack_shapefile<S: crate::zip::Source + ?Sized>(
    archive: &S,
    parts: &UnpackedParts<'_>,
    budget: &mut usize,
) -> Result<Arc<UnpackWorkspace>, UnpackError> {
    let entries = [
        ("layer.shp", Some(parts.shp)),
        ("layer.dbf", Some(parts.dbf)),
        ("layer.shx", parts.shx),
        ("layer.prj", parts.prj),
        ("layer.cpg", parts.cpg),
    ];
    // Limits checked before any folder is made; `budget` changes only once it is unpacked.
    let mut room = *budget;
    let mut need = 0u64;
    for entry in entries.iter().filter_map(|(_, e)| *e) {
        crate::zip::expands_within(entry, &mut room).map_err(UnpackError::Archive)?;
        need = need.saturating_add(entry.size);
    }
    // The spatial index the layer builds next to it takes about 112 bytes a record.
    let records = parts.shx.and_then(|e| e.size.checked_sub(100)).map_or(0, |n| n / 8);
    let need = need.saturating_add(records.saturating_mul(112).max(1 << 20));

    let workspace = create_workspace(need)?;
    let failed = |e: io::Error| UnpackError::Fallback(format!("writing the unpacked copy failed ({e})"));
    let mut buf = vec![0u8; CHUNK_BYTES];
    let mut written = 0u64;
    for (file_name, entry) in entries {
        let Some(entry) = entry else { continue };
        let mut member = crate::zip::Member::new(archive.reader(), entry.clone()).map_err(UnpackError::Archive)?;
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut out = BufWriter::with_capacity(4 * CHUNK_BYTES, opts.open(workspace.path().join(file_name)).map_err(failed)?);
        loop {
            crate::progress::check().map_err(|_| UnpackError::Cancelled)?;
            match member.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    written = written.saturating_add(n as u64);
                    check_write(written).and_then(|()| out.write_all(buf.get(..n).unwrap_or_default())).map_err(failed)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(UnpackError::Archive(member.fault().map_or_else(|| format!("{}: {e}", entry.name), str::to_string))),
            }
        }
        out.flush().map_err(failed)?;
        member.finish().map_err(UnpackError::Archive)?;
    }
    *budget = room;
    Ok(workspace)
}
