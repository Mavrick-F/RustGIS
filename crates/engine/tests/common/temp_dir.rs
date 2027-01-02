//! Temporary directories shared by engine tests.

/// A temporary directory of this thread's, removed however the test ends.
pub struct Dir(pub std::path::PathBuf);

impl Dir {
    pub fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustgis-3474-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// `name` in the temporary folder, in full: an agent's relative path is refused while the
/// project isn't saved (#3390).
pub fn temp_path(name: &str) -> String {
    std::env::temp_dir().join(name).display().to_string()
}
