//! Times one window: `window <file.jp2> <x> <y> <size> <reduce>`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n = |i: usize| a[i].parse::<u32>().unwrap();
    let data = std::fs::read(&a[1]).unwrap();
    let image = rustgis_jpeg2000::Image::open(&data).unwrap();
    let request = rustgis_jpeg2000::Request { x: n(2), y: n(3), width: n(4), height: n(4), reduce: n(5) as u8, ..Default::default() };
    for _ in 0..4 {
        let t = std::time::Instant::now();
        let bytes: u64 = image.plan(&data, &request).unwrap().iter().map(|r| r.end - r.start).sum();
        let p = t.elapsed();
        let d = image.decode(&data, &request, &Default::default()).unwrap();
        println!("{}x{} {bytes} bytes, plan {p:?}, all {:?}", d.width, d.height, t.elapsed());
    }
}
