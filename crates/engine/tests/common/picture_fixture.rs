//! Test pictures and the layouts that hold them.

#[cfg(not(target_arch = "wasm32"))]
use super::Session;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

/// A `w` x `h` PNG, each pixel the opaque colour `colours` gives it, as base64: made when the test
/// runs, for a picture whose declared size alone decides what it is answered.
#[cfg(not(target_arch = "wasm32"))]
pub fn png_b64(w: u32, h: u32, colours: impl Fn(u32, u32) -> [u8; 3]) -> String {
    use base64::Engine as _;
    let mut pm = tiny_skia::Pixmap::new(w, h).unwrap();
    for (i, px) in pm.pixels_mut().iter_mut().enumerate() {
        let i = i as u32;
        let [r, g, b] = colours(i % w, i / w);
        *px = tiny_skia::ColorU8::from_rgba(r, g, b, 255).premultiply();
    }
    base64::engine::general_purpose::STANDARD.encode(pm.encode_png().unwrap())
}

/// Removed however the test ends.
#[cfg(not(target_arch = "wasm32"))]
pub struct Dir(pub std::path::PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A folder of the test's own, removed however it ends, and a session with a layout "L".
#[cfg(not(target_arch = "wasm32"))]
pub fn picture_world(test: &str) -> (Dir, Session) {
    let dir = Dir(std::env::temp_dir().join(format!("rustgis-{test}-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut s = super::world();
    s.run("layout.new", &json!({"name": "L"})).unwrap();
    (dir, s)
}

/// A PNG of a few kilobytes, one pixel wider than a marker's image takes (2048 × 2048).
pub fn too_many_pixels_png() -> Vec<u8> {
    let mut png = Vec::new();
    image::GrayImage::from_pixel(2049, 2048, image::Luma([90]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png
}

/// A `w` x `h` PNG of one colour written to `name` in `dir`: its path, and its image as base64.
#[cfg(not(target_arch = "wasm32"))]
pub fn png_file(dir: &Dir, name: &str, (w, h): (u32, u32), colour: [u8; 3]) -> (String, String) {
    use base64::Engine as _;
    let b64 = png_b64(w, h, |_, _| colour);
    let path = dir.0.join(name);
    std::fs::write(&path, base64::engine::general_purpose::STANDARD.decode(&b64).unwrap()).unwrap();
    (path.display().to_string(), b64)
}

/// The image and file of picture `id` in the layout named `layout`.
#[cfg(not(target_arch = "wasm32"))]
pub fn picture_in(s: &Session, layout: &str, id: &serde_json::Value) -> (String, Option<String>) {
    let l = s.project.layouts.iter().find(|l| l.name == layout).unwrap();
    match &l.element(id.as_u64().unwrap() as u32).unwrap().kind {
        rustgis_map::layout::ElementKind::Picture { image, source, .. } => (image.clone(), source.clone()),
        k => panic!("not a picture: {k:?}"),
    }
}
