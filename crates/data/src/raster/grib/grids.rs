//! GRIB2's grids other than regular latitude/longitude (grid definition templates of WMO's Manual
//! on Codes, Volume I.2): Mercator (3.10), polar stereographic (3.20), Lambert conformal (3.30) and
//! Gaussian latitude/longitude (3.40).
//!
//! The first three are regular in the metres of their projection, so their raster is in that
//! system and nothing is moved: the projection comes from the section, and the first point's
//! longitude and latitude, projected, place the grid. Projections are computed by terrio-crs.
//!
//! A Gaussian grid's rows lie at the zeros of a Legendre polynomial, nearly evenly spaced (all but
//! the outermost within about a hundredth of a row). A raster's rows are even, so they are laid out
//! evenly from the first to the last with their values as they are, and how far that moves the row
//! it moves most is said. A reduced Gaussian grid has fewer points in the rows near the poles: each
//! cell takes the value of the nearest point of its row, and that is said too.

use super::{
    Grid, On, SCAN_ALTERNATE, SCAN_I_NEGATIVE, SCAN_J_CONSECUTIVE, SCAN_J_POSITIVE, Skip, be, checked, lon_span, round6, signed, spacing,
};
use crate::loss::{LossCode, Note};
use crate::raster::crs::{Crs, CustomCrs, transformer_of};
use rustgis_geom::Coord;

type Read<T> = std::result::Result<T, Skip>;

/// The most rows between a pole and the equator read: about six times the finest models' (N1280 to
/// N2560).
const MAX_N: u32 = 16384;

/// Angles in the projected templates are millionths of a degree.
const MICRO: f64 = 1e-6;

/// The kilometres of a degree of latitude, to say how far a point is moved.
const KM_A_DEGREE: f64 = 111.2;

fn damaged<T>(why: &str) -> Read<T> {
    Err(Skip::Damaged(why.to_string()))
}

fn other<T>(why: impl Into<String>) -> Read<T> {
    Err(Skip::Other(why.into()))
}

/// The projection of a grid's points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Projection {
    kind: Kind,
    /// The longitude of the meridian along the y axis.
    lon0: f64,
    ellipsoid: Ellipsoid,
    /// The angle a Mercator grid says it is turned from the equator by, though its corners are
    /// those of one that isn't.
    turned: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Mercator {
        true_scale: f64,
    },
    /// `true_scale` is negative when the projection's centre is the South Pole.
    PolarStereographic {
        true_scale: f64,
    },
    Lambert {
        lat0: f64,
        first: f64,
        second: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ellipsoid {
    Wgs84,
    Grs80,
    /// The semi-major and semi-minor axes, in metres (the same for a sphere).
    Axes(f64, f64),
}

impl Projection {
    fn proj4(&self) -> String {
        let lon0 = self.lon0;
        let mut p = match self.kind {
            Kind::Mercator { true_scale } => format!("+proj=merc +lat_ts={true_scale} +lon_0={lon0}"),
            Kind::PolarStereographic { true_scale } => {
                format!("+proj=stere +lat_0={} +lat_ts={true_scale} +lon_0={lon0}", if true_scale < 0.0 { -90 } else { 90 })
            }
            Kind::Lambert { lat0, first, second } => format!("+proj=lcc +lat_1={first} +lat_2={second} +lat_0={lat0} +lon_0={lon0}"),
        };
        p.push_str(" +x_0=0 +y_0=0");
        p.push_str(&match self.ellipsoid {
            Ellipsoid::Wgs84 => " +ellps=WGS84".to_string(),
            Ellipsoid::Grs80 => " +ellps=GRS80".to_string(),
            Ellipsoid::Axes(a, b) if a == b => format!(" +R={a}"),
            Ellipsoid::Axes(a, b) => format!(" +a={a} +b={b}"),
        });
        p.push_str(" +units=m +no_defs");
        p
    }

    /// The raster's coordinate system. Added to the run's table, so only for a grid that is read.
    pub(super) fn crs(&self) -> Result<Crs, String> {
        let label = match self.kind {
            Kind::Mercator { .. } => "GRIB Mercator",
            Kind::PolarStereographic { .. } => "GRIB polar stereographic",
            Kind::Lambert { .. } => "GRIB Lambert conformal",
        };
        Crs::custom(CustomCrs { proj4: self.proj4(), label: label.to_string(), ..CustomCrs::default() })
    }

    /// What to say of the grid, besides its earth.
    pub(super) fn note(&self) -> Option<Note> {
        self.turned.map(|angle| {
            Note::plain(format!(
                "its section says it is turned from the equator by {}°, but its first and last points are those of a grid that isn't: it is read as they say",
                round6(angle)
            ))
        })
    }

    /// The projection's coordinates of a place.
    fn project(&self, lon: f64, lat: f64) -> Option<Coord> {
        transformer_of(&self.proj4()).ok()?.from_lonlat(Coord::new(lon, lat)).filter(|c| c.is_finite())
    }
}

/// The scaled value at octets `o..o + 5`: a scale factor (signed) and four octets, `None` when missing.
fn scaled(s: &[u8], o: usize) -> Option<f64> {
    let (factor, value) = (*s.get(o)?, be(s, o + 1, 4));
    (factor != 0xff && value != u32::MAX).then(|| f64::from(value) / 10f64.powi(signed(s, o, 1) as i32))
}

/// The earth's shape (code table 3.2) as axes, and its description when it isn't WGS 84's (or near
/// enough).
fn earth(s: &[u8]) -> Read<(Ellipsoid, Option<&'static str>)> {
    let shape = s.get(14).copied().unwrap_or(255);
    let sphere = |r: f64, text| (Ellipsoid::Axes(r, r), Some(text));
    // The axes of a spheroid the file gives, in units of `unit` metres.
    let given = |unit: f64| match (scaled(s, 20), scaled(s, 25)) {
        (Some(a), Some(b)) => Ok((Ellipsoid::Axes(a * unit, b * unit), Some("a spheroid the file gives"))),
        _ => damaged("a grid without the axes of its earth"),
    };
    let found = match shape {
        0 => sphere(6_367_470.0, "a sphere of radius 6,367,470 m"),
        1 => match scaled(s, 15) {
            Some(r) => sphere(r, "a sphere of a radius the file gives"),
            None => return damaged("a grid without the radius of its earth"),
        },
        2 => (Ellipsoid::Axes(6_378_160.0, 6_356_775.0), Some("the IAU 1965 spheroid")),
        3 => given(1000.0)?,
        4 => (Ellipsoid::Grs80, None),
        5 | 10 => (Ellipsoid::Wgs84, None),
        6 => sphere(6_371_229.0, "a sphere of radius 6,371,229 m"),
        7 => given(1.0)?,
        8 => sphere(6_371_200.0, "a sphere of radius 6,371,200 m"),
        9 => (Ellipsoid::Axes(6_377_563.396, 6_356_256.909), Some("the Airy 1830 spheroid")),
        _ => return other(format!("projected grids on an earth of shape {shape} (code table 3.2)")),
    };
    // A radius that isn't the Earth's is damage, and would be read as another body's.
    match found.0 {
        Ellipsoid::Axes(a, b) if !(6.3e6..6.45e6).contains(&a) || !(6.3e6..=a).contains(&b) => {
            damaged("a grid on an earth of another size")
        }
        _ => Ok(found),
    }
}

/// An angle in millionths of a degree at octets `o..o + 4`, at most `most` either way.
fn angle(s: &[u8], o: usize, most: f64) -> Read<f64> {
    let v = signed(s, o, 4) as f64 * MICRO;
    if v.abs() <= most { Ok(v) } else { damaged("a projected grid with an angle past the globe's") }
}

/// What a projected template says besides its projection.
struct Layout {
    first: (f64, f64),
    step: (f64, f64),
    scan: u8,
    /// How far the first point is along x, where the projection alone doesn't tell which way round
    /// the globe it is.
    x1: Option<f64>,
}

/// A grid definition section of a projected template: 3.10, 3.20 or 3.30.
pub(super) fn projected(s: &[u8], template: u32) -> Read<Grid> {
    let least = match template {
        10 => 72,
        20 => 65,
        _ => 81,
    };
    if s.len() < least {
        return damaged("a damaged grid definition section");
    }
    let (ellipsoid, earth) = earth(s)?;
    let (ni, nj) = (be(s, 30, 4), be(s, 34, 4));
    if ni == 0 || nj == 0 || ni == u32::MAX || nj == u32::MAX {
        return other("quasi-regular grids");
    }
    let first = (angle(s, 42, 360.0)?, angle(s, 38, 90.0)?);
    let true_scale = angle(s, 47, 90.0)?;
    // Millimetres; all ones, missing, reads as none.
    let metres = |o: usize| f64::from(Some(be(s, o, 4)).filter(|v| *v != u32::MAX).unwrap_or(0)) / 1000.0;
    let (projection, at) = if template == 10 {
        let turned = f64::from(be(s, 60, 4)) * MICRO;
        let scan = byte(s, 59);
        // Round the globe the grid's way from its first longitude to its last: the meridian in the
        // middle of the map is Greenwich where that crosses no edge, else 180°, else the grid's own.
        let last = angle(s, 55, 360.0)?;
        let span = if ni > 1 { lon_span(first.0, last, scan) } else { 0.0 };
        let west = if scan & SCAN_I_NEGATIVE != 0 { first.0 - span } else { first.0 };
        let within = |lon0: f64| (west - lon0 + 180.0).rem_euclid(360.0) + span <= 360.0;
        let lon0 =
            [0.0, 180.0].into_iter().find(|l| within(*l)).unwrap_or_else(|| round6((west + span / 2.0 + 180.0).rem_euclid(360.0) - 180.0));
        let projection = Projection { kind: Kind::Mercator { true_scale }, lon0, ellipsoid, turned: (turned != 0.0).then_some(turned) };
        // x is the longitude times a constant: taken from a place a quarter turn away, so a first
        // point on the map's edge isn't put on the other one.
        let Some(quarter) = projection.project(lon0 + 90.0, 0.0) else {
            return damaged("a projection that can't be computed");
        };
        let from = (west - lon0 + 180.0).rem_euclid(360.0) - 180.0;
        let a_degree = quarter.x / 90.0;
        let east = if scan & SCAN_I_NEGATIVE != 0 { from + span } else { from };
        let step = (metres(64), metres(68));
        // The last point is given too: increments that don't lead to it leave one of them wrong,
        // unless the grid is turned. NOAA's National Blend of Models writes a longitude as that
        // angle on grids that aren't, which their corners show.
        let last_lat = angle(s, 51, 90.0)?;
        let rows = match (projection.project(lon0, first.1), projection.project(lon0, last_lat)) {
            (Some(a), Some(b)) => (b.y - a.y).abs(),
            _ => return damaged("a Mercator grid that reaches a pole"),
        };
        let off = |length: f64, n: u32, step: f64| (length - f64::from(n - 1) * step).abs() / step;
        let (across, down) = (off(span * a_degree, ni, step.0), off(rows, nj, step.1));
        if turned != 0.0 && !(across <= 0.5 && down <= 0.5) {
            return other("Mercator grids turned from the equator");
        }
        if across > 1.0 || down > 1.0 {
            return damaged("a Mercator grid whose increments don't lead to its last point");
        }
        (projection, Layout { first, step, scan, x1: Some(east * a_degree) })
    } else {
        let centre = byte(s, 63);
        if centre & 0x40 != 0 {
            return other("bipolar projected grids");
        }
        let kind = if template == 20 {
            // The scale is true at a latitude on the centre's side, whatever sign it is written with.
            let true_scale = if centre & 0x80 != 0 { -true_scale.abs() } else { true_scale.abs() };
            if true_scale == 0.0 {
                return damaged("a polar stereographic grid of true scale at the equator");
            }
            Kind::PolarStereographic { true_scale }
        } else {
            // Increments are metres of the projection's plane, whose scale is true at the parallels.
            // The standard gives them at LaD, which is one of the two in every file seen; where it
            // isn't, ecCodes reads them so too.
            Kind::Lambert { lat0: true_scale, first: angle(s, 65, 90.0)?, second: angle(s, 69, 90.0)? }
        };
        let lon0 = angle(s, 51, 360.0)?;
        // −180° to 180°, as other programs write the same system.
        let lon0 = if lon0 > 180.0 { round6(lon0 - 360.0) } else { round6(lon0) };
        (Projection { kind, lon0, ellipsoid, turned: None }, Layout { first, step: (metres(55), metres(59)), scan: byte(s, 64), x1: None })
    };
    let Layout { first, step: (dx, dy), scan, x1 } = at;
    if scan & 0x0f != 0 {
        return other("grids whose rows are offset or shortened (scanning mode bits 5 to 8)");
    }
    if dx <= 0.0 || dy <= 0.0 {
        return damaged("a projected grid without its increments");
    }
    let Some(at) = projection.project(first.0, first.1) else {
        return damaged("a projected grid whose first point can't be projected");
    };
    let (x, y) = (x1.unwrap_or(at.x), at.y);
    let y2 = y + f64::from(nj - 1) * if scan & SCAN_J_POSITIVE != 0 { dy } else { -dy };
    let x2 = x + f64::from(ni - 1) * if scan & SCAN_I_NEGATIVE != 0 { -dx } else { dx };
    // Every projection here puts the globe, but for the pole across from its own, within this.
    if [x, y, x2, y2].iter().any(|v| v.abs() > 1e8) {
        return damaged("a projected grid that isn't on the globe");
    }
    // Flag table 3.3, bit 5: u and v are along the grid's x and y. On a Mercator grid (one turned
    // from the equator is refused) those are east and north.
    let along_grid = !matches!(projection.kind, Kind::Mercator { .. }) && byte(s, 46) & 0x08 != 0;
    Ok(Grid {
        ni: ni as usize,
        nj: nj as usize,
        lat1: y,
        lon1: x,
        lat2: y2,
        lon2: x2,
        dx,
        dy,
        scan,
        earth,
        along: along_grid,
        on: On::Projected(projection),
    })
}

fn byte(s: &[u8], o: usize) -> u8 {
    s.get(o).copied().unwrap_or(0)
}

/// A Gaussian grid as it is laid out, and the points of each of its rows, in scanning order, when
/// it is a reduced one.
pub(super) fn gaussian(s: &[u8], unit: f64, earth: Option<&'static str>) -> Read<(Grid, Option<Vec<usize>>)> {
    if s.len() < 72 {
        return damaged("a damaged grid definition section");
    }
    let (ni, nj, n) = (be(s, 30, 4), be(s, 34, 4), be(s, 67, 4));
    if n == 0 || nj == 0 {
        return damaged("a Gaussian grid without its number of rows");
    }
    if n > MAX_N {
        return other(format!("Gaussian grids of more than {MAX_N} rows from pole to equator"));
    }
    if nj > 2 * n {
        return damaged("a Gaussian grid of more rows than its number says");
    }
    let deg = |o: usize| signed(s, o, 4) as f64 * unit;
    let (lat1, lon1, lat2, lon2) = (deg(46), deg(50), deg(55), deg(59));
    let scan = byte(s, 71);
    let reduced = byte(s, 10) != 0;
    if reduced != (ni == u32::MAX || ni == 0) {
        return damaged("a Gaussian grid that is both regular and reduced");
    }
    let per_row = if reduced { Some(points_per_row(s, nj as usize, scan)?) } else { None };
    let (ni, dx) = match &per_row {
        Some(p) => {
            let most = p.iter().copied().max().unwrap_or(0);
            let dx = 360.0 / most as f64;
            // Rows round the whole globe from one meridian: a part's rows start each at its own.
            if (lon_span(lon1, lon2, scan) + dx - 360.0).abs() > dx * 0.5 {
                return other("reduced Gaussian grids of a part of the globe");
            }
            (most, dx)
        }
        None => (ni as usize, even_longitudes(s, unit, ni, lon_span(lon1, lon2, scan))?),
    };
    let (dy, shift) = rows(n as usize, nj as usize, lat1, lat2, scan & SCAN_J_POSITIVE != 0)?;
    let along = per_row.as_ref().map(|p| Along::of(p, ni, |j| lat1 + (lat2 - lat1) * j as f64 / (nj.max(2) - 1) as f64));
    let grid = Grid { ni, nj: nj as usize, lat1, lon1, lat2, lon2, dx, dy, scan, earth, along: false, on: On::Gaussian { shift, along } };
    Ok((checked(grid)?, per_row))
}

/// The step of a regular Gaussian grid's columns. Its increment is often rounded to a thousandth
/// of a degree (NCEP's CFS gives 0.938° for 360°/384), which adds up to a tenth of a column over
/// a row, so the step is the one that goes round the globe or from the first longitude to the last.
fn even_longitudes(s: &[u8], unit: f64, ni: u32, span: f64) -> Read<f64> {
    let di = be(s, 63, 4);
    let given = (byte(s, 54) & 0x20 != 0 && di != u32::MAX).then(|| f64::from(di) * unit);
    if ni < 2 {
        return Ok(given.unwrap_or(f64::NAN));
    }
    let step = spacing(span, ni as usize);
    if given.is_some_and(|d| (d - step).abs() * f64::from(ni - 1) > step * 0.5) {
        return damaged("a Gaussian grid whose increment doesn't lead to its last longitude");
    }
    let whole = 360.0 / f64::from(ni);
    Ok(if (whole - step).abs() * f64::from(ni - 1) <= 1e-3 + 1e-9 { whole } else { step })
}

/// How far a reduced grid's points are moved along their rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Along {
    /// The fewest and most points a row has.
    fewest: usize,
    most: usize,
    /// The farthest a cell is from the point it takes its value from.
    km: f64,
}

impl Along {
    fn of(per_row: &[usize], most: usize, lat: impl Fn(usize) -> f64) -> Along {
        let gcd = |mut a: usize, mut b: usize| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a.max(1)
        };
        let mut km = 0f64;
        for (j, &n) in per_row.iter().enumerate() {
            // Cell c is at c/most of the turn, point p at p/n: over all cells, c × n is each
            // multiple of their common divisor from a multiple of `most`, up to half of it.
            let g = gcd(n, most);
            let turn = (g * (most / g / 2)) as f64 / most as f64 / n.max(1) as f64;
            km = km.max(turn * 360.0 * KM_A_DEGREE * lat(j).to_radians().cos().abs());
        }
        Along { fewest: per_row.iter().copied().min().unwrap_or(0), most, km }
    }
}

/// The list of a reduced grid's points in each row, which follows the template.
fn points_per_row(s: &[u8], nj: usize, scan: u8) -> Read<Vec<usize>> {
    if byte(s, 11) != 1 {
        return other("reduced Gaussian grids whose list isn't the points of each row");
    }
    if scan & (SCAN_I_NEGATIVE | SCAN_J_CONSECUTIVE | SCAN_ALTERNATE) != 0 {
        return other("reduced Gaussian grids scanned otherwise than west to east, row by row");
    }
    let size = usize::from(byte(s, 10));
    let list = s.get(72..).unwrap_or_default();
    if size > 4 || list.len() < nj.saturating_mul(size) {
        return damaged("a reduced grid without the points of each of its rows");
    }
    let rows: Vec<usize> = list.chunks_exact(size).take(nj).map(|c| be(c, 0, size) as usize).collect();
    let sum = rows.iter().fold(0usize, |a, n| a.saturating_add(*n));
    if rows.contains(&0) || sum != be(s, 6, 4) as usize {
        return damaged("a reduced grid whose rows don't add up to its points");
    }
    Ok(rows)
}

/// The even spacing `nj` rows of the Gaussian grid of `n` rows from pole to equator are laid out
/// with, from `lat1` to `lat2`, and the most, in degrees, it moves one.
fn rows(n: usize, nj: usize, lat1: f64, lat2: f64, north: bool) -> Read<(f64, f64)> {
    let (top, bottom) = if north { (lat2, lat1) } else { (lat1, lat2) };
    let lats = latitudes(n);
    let near = 90.0 / n as f64;
    // The row the grid's first is, and that its last is the one `nj` later: the file rounds them
    // (a millionth of a degree), and gives the number of rows apart.
    let first = lats.partition_point(|l| *l > top + near * 0.1);
    let own = lats.get(first..first + nj).unwrap_or_default();
    let is = |l: Option<&f64>, given: f64| l.is_some_and(|l| (l - given).abs() <= near * 0.1);
    if !is(own.first(), top) || !is(own.last(), bottom) {
        return damaged("a Gaussian grid whose latitudes aren't those of its number of rows");
    }
    if nj < 2 {
        return Ok((near, 0.0));
    }
    let dy = (top - bottom) / (nj - 1) as f64;
    let shift = own.iter().enumerate().map(|(j, l)| (l - (top - j as f64 * dy)).abs()).fold(0.0, f64::max);
    // No more than the file's own rounding isn't a move.
    Ok((dy, if shift <= 2e-6 { 0.0 } else { shift }))
}

/// The first zeros of the Bessel function J0 (Abramowitz and Stegun, table 9.5).
const J0: [f64; 6] = [
    2.404_825_557_695_773,
    5.520_078_110_286_311,
    8.653_727_912_911_013,
    11.791_534_439_014_281,
    14.930_917_708_487_787,
    18.071_063_967_910_924,
];

/// The latitudes of the Gaussian grid of `n` rows from pole to equator, north to south: 2n, where
/// the Legendre polynomial of degree 2n is 0 in the sine of the latitude.
///
/// Each colatitude starts from Olver's asymptotic form, `θ = ψ + (ψ cot ψ − 1) / (8 ψ (m + ½)²)`
/// with `ψ = j / (m + ½)`, `j` a zero of J0 (NIST DLMF 18.16(ii); McMahon's expansion of `j`, DLMF
/// 10.21(vi), past the first few), within two millionths of a degree for n over 64; a coarser
/// grid's are then refined by Newton's method.
pub(super) fn latitudes(n: usize) -> Vec<f64> {
    let degree = 2 * n;
    let nu = degree as f64 + 0.5;
    let mut half: Vec<f64> = Vec::with_capacity(n);
    for k in 1..=n {
        let j = J0.get(k - 1).copied().unwrap_or_else(|| {
            let b = (k as f64 - 0.25) * std::f64::consts::PI;
            let e = 8.0 * b;
            b + 1.0 / e - 124.0 / (3.0 * e.powi(3)) + 120_928.0 / (15.0 * e.powi(5))
        });
        let psi = j / nu;
        let mut theta = psi + (psi / psi.tan() - 1.0) / (8.0 * psi * nu * nu);
        if n <= 64 {
            for _ in 0..4 {
                // P(x), and its derivative by θ: dP/dθ = m (x P − Q) / sin θ, Q the degree before.
                let x = theta.cos();
                let (mut q, mut p) = (1.0, x);
                for m in 2..=degree {
                    let m = m as f64;
                    (q, p) = (p, ((2.0 * m - 1.0) * x * p - (m - 1.0) * q) / m);
                }
                let slope = degree as f64 * (x * p - q) / theta.sin();
                theta -= p / slope;
            }
        }
        half.push(90.0 - theta.to_degrees());
    }
    let south: Vec<f64> = half.iter().rev().map(|l| -l).collect();
    half.extend(south);
    half
}

/// A reduced grid's values laid out on its even grid, `ni` cells a row, still in scanning order:
/// each cell the value of the nearest point of its row (the one to the east when two are as near).
pub(super) fn spread(values: &[f32], per_row: &[usize], ni: usize) -> Read<Vec<f32>> {
    let mut out = Vec::new();
    out.try_reserve_exact(ni.saturating_mul(per_row.len())).map_err(|_| Skip::TooLarge)?;
    let mut from = 0usize;
    for &n in per_row {
        let Some(row) = values.get(from..from + n) else {
            return damaged("a field whose values don't fill its grid");
        };
        from += n;
        for c in 0..ni {
            let p = (2 * c as u64 * n as u64 + ni as u64) / (2 * ni as u64);
            out.push(row.get(if p as usize == n { 0 } else { p as usize }).copied().unwrap_or(f32::NAN));
        }
    }
    Ok(out)
}

/// What laying out a Gaussian grid evenly changes, as a loss; `None` when it changes nothing.
pub(super) fn note(grid: &Grid, shift: f64, along: Option<Along>) -> Option<Note> {
    let along = along.filter(|a| a.km > 0.0);
    let rows = (shift > 0.0).then(|| {
        format!(
            "its rows aren't evenly spaced (Gaussian latitudes) and are drawn evenly from its first to its last, moved by up to {}° ({:.1} km, {:.1}% of a row)",
            round6(shift),
            shift * KM_A_DEGREE,
            100.0 * shift / grid.dy
        )
    });
    let points = along.map(|a| {
        format!(
            "its rows have {} to {} points each (a reduced grid) and are drawn with {} cells each, a cell with the value of the nearest point of its row, up to {:.1} km away; no point is left out",
            a.fewest, a.most, a.most, a.km
        )
    });
    let text = match (rows, points) {
        (Some(r), Some(p)) => format!("{r}; {p}"),
        (one, two) => one.or(two)?,
    };
    Some(Note::loss(LossCode::ApproximatedCellPlaces, text))
}
