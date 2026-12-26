//! A flat plane in metres around one lot. A layer in longitude and latitude is laid flat by the
//! lengths of a degree on the WGS 84 ellipsoid at the lot, which keeps the sides of a lot a
//! kilometre across to a millimetre or so; a projected layer's own plane is only scaled.

use geo::Coord;

/// A vector's length. `hypot` takes several times as long to be safe for lengths no lot has.
pub fn long(v: Coord<f64>) -> f64 {
    (v.x * v.x + v.y * v.y).sqrt()
}

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    origin: [f64; 2],
    scale: [f64; 2],
}

impl Frame {
    /// The plane around `(lon, lat)` in degrees.
    pub fn lonlat(lon: f64, lat: f64) -> Frame {
        const A: f64 = 6_378_137.0;
        const E2: f64 = 0.006_694_379_990_141_316;
        let lat_r = lat.clamp(-89.9, 89.9).to_radians();
        let w2 = 1.0 - E2 * lat_r.sin().powi(2);
        let east = A / w2.sqrt() * lat_r.cos();
        let north = A * (1.0 - E2) / (w2 * w2.sqrt());
        Frame { origin: [lon, lat], scale: [east.to_radians(), north.to_radians()] }
    }

    /// The plane of a projected system whose unit is `unit` metres, around `(x, y)`.
    pub fn plane(x: f64, y: f64, unit: f64) -> Frame {
        Frame { origin: [x, y], scale: [unit, unit] }
    }

    /// Metres in one unit of each of the layer's coordinates.
    pub fn scale(&self) -> [f64; 2] {
        self.scale
    }

    /// A place of the layer in the plane.
    pub fn to(&self, p: [f64; 2]) -> Coord<f64> {
        Coord { x: (p[0] - self.origin[0]) * self.scale[0], y: (p[1] - self.origin[1]) * self.scale[1] }
    }

    /// A place of the plane in the layer's coordinates.
    pub fn back(&self, c: Coord<f64>) -> [f64; 2] {
        [c.x / self.scale[0] + self.origin[0], c.y / self.scale[1] + self.origin[1]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lot_in_degrees_has_its_lengths_on_the_ground() {
        let f = Frame::lonlat(-77.1, 38.88);
        for (dx, dy) in [(0.0, 0.002), (0.002, 0.0), (0.0015, -0.001)] {
            let c = f.to([-77.1 + dx, 38.88 + dy]);
            let there = rustgis_data::Coord::new(-77.1 + dx, 38.88 + dy);
            let true_length = rustgis_geom::wgs84_distance_m(rustgis_data::Coord::new(-77.1, 38.88), there);
            assert!((c.x.hypot(c.y) - true_length).abs() < 0.005, "{} {true_length}", c.x.hypot(c.y));
            let b = f.back(c);
            assert!((b[0] - there.x).abs() < 1e-12 && (b[1] - there.y).abs() < 1e-12);
        }
    }
}
