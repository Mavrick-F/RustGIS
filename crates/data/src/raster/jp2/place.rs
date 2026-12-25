//! Where a JPEG 2000 picture lies: its GeoJP2 box (a one-pixel GeoTIFF), else its GMLJP2 box (a
//! GML rectified grid or envelope). A world file beside it is applied after reading, as for a scan.
//!
//! The axis order of a GMLJP2 grid is the writers' most common mistake. By GML, a system named by
//! a URN writes its coordinates in the order EPSG gives its axes (latitude or northing first for
//! many); a grid whose own steps show that it was written east first all the same is read so, and
//! said.

use super::super::pam::Pam;
use super::super::{Crs, Exact, assumed_wgs84_note, crs::epsg_north_first, crs_set_aside, geotiff};
use crate::loss::{LossCode, Note};
use crate::{DataError, Result};

/// The most GML read from a file: a rectified grid takes a few kilobytes.
const MAX_GML: usize = 4 << 20;
/// The most elements of it looked at.
const MAX_NODES: u32 = 200_000;

/// A placed picture.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Place {
    /// Pixel corners to coordinates, in GDAL's order: x, x per column, x per row, y, y per column,
    /// y per row.
    pub affine: [f64; 6],
    pub crs: Crs,
    /// The system is WGS 84, assumed.
    pub assumed: bool,
    /// The system is the `"crs"` given.
    pub given: bool,
    pub notes: Vec<Note>,
}

/// What a file's boxes and sidecar say of where it lies.
pub(crate) struct Found {
    affine: Option<[f64; 6]>,
    crs: Option<Crs>,
    geographic: bool,
    refused: bool,
    unplaced: String,
    /// The no-data value a GeoJP2 box gives.
    pub nodata: Option<Exact>,
    notes: Vec<Note>,
}

/// Reads the georeference of a picture `size` pixels large from its boxes, each when it has it, and
/// from the `.aux.xml` sidecar beside it, which takes precedence as it does for a GeoTIFF. A box
/// that can't be read is said, and the next one is used.
pub(crate) fn find(geojp2: Option<&[u8]>, gml: Option<&str>, size: (u32, u32), pam: Option<&Pam>) -> Found {
    let mut found = Found {
        affine: None,
        crs: None,
        geographic: false,
        refused: false,
        unplaced: "it has a georeference but no coordinate system".into(),
        nodata: None,
        notes: Vec::new(),
    };
    let mut unread = |what: &str, why: String| {
        found.notes.push(Note::loss(LossCode::DroppedGeoreference, format!("its {what} box can't be read ({why}): it is left out")));
    };
    match geojp2.map(geotiff::box_geo) {
        Some(Ok(geo)) => {
            found.affine = geo.affine;
            found.crs = geo.crs;
            found.geographic = geo.geographic;
            found.refused = geo.refused;
            found.unplaced = geo.unplaced;
            found.nodata = geo.nodata;
        }
        Some(Err(e)) => unread("GeoJP2", e.to_string()),
        None => {}
    }
    // The GML is used for what the GeoTIFF doesn't give: the whole place, or its system.
    if found.affine.is_none() || found.crs.is_none() {
        match gml.map(|text| read_gml(text, size)) {
            Some(Ok(Some(grid))) => {
                if found.affine.is_none() {
                    found.affine = Some(grid.affine);
                    found.notes.extend(grid.notes);
                }
                if found.crs.is_none()
                    && let Some(crs) = grid.crs
                {
                    found.crs = Some(crs);
                } else if found.crs.is_none()
                    && let Some(name) = grid.unknown
                {
                    found.refused = true;
                    found.unplaced = format!("its GMLJP2 box names {name}, a coordinate system RustGIS doesn't know");
                }
            }
            Some(Err(why)) => unread("GMLJP2", why),
            Some(Ok(None)) | None => {}
        }
    }
    if let Some(pam) = pam {
        if let Some(t) = pam.transform {
            let grid = [t.origin_x, t.pixel_width, 0.0, t.origin_y, 0.0, t.pixel_height];
            if found.affine.replace(grid).is_some_and(|own| own != grid) {
                found.notes.push(Note::loss(
                    LossCode::DroppedGeoreference,
                    "its .aux.xml sidecar's transform overrides the JPEG 2000 file's embedded transform",
                ));
            }
        }
        if let Some(crs) = pam.crs {
            if found.crs.replace(crs).is_some_and(|own| own != crs) {
                found.notes.push(Note::loss(
                    LossCode::DroppedGeoreference,
                    "its .aux.xml sidecar's coordinate system overrides the JPEG 2000 file's embedded coordinate system",
                ));
            }
            found.refused = false;
        }
    }
    found
}

impl Found {
    /// Where the picture lies, in `given` when the file names no usable system: `None` for one
    /// with no coordinates (a plain picture), and an error saying the way out for one whose system
    /// isn't known.
    pub fn place(self, size: (u32, u32), given: Option<Crs>) -> Result<(Option<Place>, Vec<Note>)> {
        let Some(affine) = self.affine else { return Ok((None, self.notes)) };
        let mut notes = self.notes;
        let (crs, assumed, by_given) = match (self.crs, given) {
            (Some(own), given) => {
                if let Some(given) = given.filter(|g| *g != own) {
                    notes.push(Note::plain(crs_set_aside(given, own)));
                }
                (own, false, false)
            }
            (None, Some(given)) => {
                notes.push(Note::plain(format!("{}: read in {}, the coordinate system given", self.unplaced, given.label())));
                (given, false, true)
            }
            (None, None) if self.geographic && !self.refused => {
                notes.push(Note::loss(LossCode::AssumedCrs, geotiff::NO_EPSG_GEOGRAPHIC));
                (Crs::LonLat, true, false)
            }
            (None, None) if !self.refused && in_degrees(affine, size) => {
                notes.push(Note::loss(LossCode::AssumedCrs, assumed_wgs84_note("it doesn't say its coordinate system")));
                (Crs::LonLat, true, false)
            }
            (None, None) => return Err(DataError::Format(format!("{}: {}", self.unplaced, geotiff::GIVE_CRS))),
        };
        notes.extend(super::super::planetary::note_of(crs).map(Note::plain));
        Ok((Some(Place { affine, crs, assumed, given: by_given, notes: notes.clone() }), notes))
    }
}

/// Whether a picture's corners could all be degrees of longitude and latitude.
fn in_degrees([x, xc, xr, y, yc, yr]: [f64; 6], (w, h): (u32, u32)) -> bool {
    let (w, h) = (f64::from(w), f64::from(h));
    [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].into_iter().all(|(c, r)| {
        (-180.0..=180.0).contains(&(x + c * xc + r * xr)) && (-90.0..=90.0).contains(&(y + c * yc + r * yr))
    })
}

/// A grid a GMLJP2 box describes.
#[derive(Debug, PartialEq)]
struct Grid {
    affine: [f64; 6],
    crs: Option<Crs>,
    /// The name of a system it gives that RustGIS doesn't know.
    unknown: Option<String>,
    notes: Vec<Note>,
}

fn numbers(text: Option<&str>) -> Option<Vec<f64>> {
    let text = text?;
    let parsed: Option<Vec<f64>> = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
        .take(8)
        .map(|w| w.parse::<f64>().ok().filter(|v| v.is_finite()))
        .collect();
    parsed.filter(|v| v.len() >= 2)
}

/// The first rectified grid, else the first envelope, of a GMLJP2 box: `None` when the GML has
/// neither (it may hold only features or styles).
fn read_gml(text: &str, (w, h): (u32, u32)) -> std::result::Result<Option<Grid>, String> {
    let text = text.trim_start_matches('\u{feff}').trim_end_matches('\0');
    if text.len() > MAX_GML {
        return Err(format!("it is over {} MiB", MAX_GML >> 20));
    }
    let opts = roxmltree::ParsingOptions { nodes_limit: MAX_NODES, ..Default::default() };
    let doc = crate::xml::parse(text, opts)?;
    let local = |n: &roxmltree::Node, name: &str| n.is_element() && n.tag_name().name() == name;
    // The system's name: on the element, or on the nearest one round it that gives one.
    let named = |n: roxmltree::Node| n.ancestors().find_map(|a| a.attribute("srsName")).map(str::to_string);
    if let Some(grid) = doc.descendants().find(|n| local(n, "RectifiedGrid") || local(n, "ReferenceableGridByVectors")) {
        let pos = grid.descendants().find(|n| local(n, "pos") || local(n, "coordinates"));
        let origin = numbers(pos.and_then(|n| n.text())).ok_or("its grid gives no origin")?;
        let vectors: Vec<_> = grid.descendants().filter(|n| local(n, "offsetVector")).take(3).collect();
        let [col, row] = vectors.as_slice() else { return Err(format!("its grid has {} offset vectors, not 2", vectors.len())) };
        let name = pos.and_then(named).or_else(|| named(*col)).or_else(|| named(grid));
        let col = numbers(col.text()).ok_or("its first offset vector can't be read")?;
        let row = numbers(row.text()).ok_or("its second offset vector can't be read")?;
        let pair = |v: &[f64]| (v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0));
        let (mut origin, mut col, mut row) = (pair(&origin), pair(&col), pair(&row));
        let (crs, unknown, north_first) = system(name.as_deref());
        let mut notes = Vec::new();
        if north_first {
            // Written north first, columns step along the second axis. Columns that step along
            // the first alone, and rows along the second, are an east-first grid under a name that
            // says otherwise, unless the picture lies on its side, which hardly any does.
            if col.0 != 0.0 && col.1 == 0.0 && row.0 == 0.0 && row.1 != 0.0 {
                notes.push(Note::plain(format!(
                    "its GMLJP2 grid is written east first, though {} is north first: it is read as written",
                    name.as_deref().unwrap_or("its system")
                )));
            } else {
                let swap = |(a, b): (f64, f64)| (b, a);
                (origin, col, row) = (swap(origin), swap(col), swap(row));
            }
        }
        // The origin is the first pixel's centre.
        let affine =
            [origin.0 - (col.0 + row.0) / 2.0, col.0, row.0, origin.1 - (col.1 + row.1) / 2.0, col.1, row.1];
        let det = col.0 * row.1 - row.0 * col.1;
        if !det.is_normal() || !affine.iter().all(|v| v.is_finite()) {
            return Err("its grid's pixels have no area".into());
        }
        return Ok(Some(Grid { affine, crs, unknown, notes }));
    }
    let corners = |n: &roxmltree::Node| {
        let corner = |name: &str| numbers(n.children().find(|c| local(c, name)).and_then(|c| c.text()));
        corner("lowerCorner").zip(corner("upperCorner")).or_else(|| {
            let mut all = n.children().filter(|c| local(c, "pos"));
            numbers(all.next().and_then(|c| c.text())).zip(numbers(all.next().and_then(|c| c.text())))
        })
    };
    let Some((envelope, (low, high))) =
        doc.descendants().filter(|n| local(n, "Envelope")).find_map(|n| corners(&n).map(|c| (n, c)))
    else {
        return Ok(None);
    };
    let name = named(envelope);
    let (crs, unknown, north_first) = system(name.as_deref());
    let at = |v: &[f64]| {
        let (a, b) = (v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0));
        if north_first { (b, a) } else { (a, b) }
    };
    let ((west, south), (east, north)) = (at(&low), at(&high));
    let (dx, dy) = ((east - west) / f64::from(w.max(1)), (north - south) / f64::from(h.max(1)));
    if !(dx.is_normal() && dy.is_normal() && dx > 0.0 && dy > 0.0) {
        return Err("its envelope has no area".into());
    }
    let notes = vec![Note::plain("its GMLJP2 box gives only the picture's envelope: it is placed north up over it")];
    Ok(Some(Grid { affine: [west, dx, 0.0, north, 0.0, -dy], crs, unknown, notes }))
}

/// A system by its `srsName`, or the name when it isn't known, and whether its coordinates are
/// written north (or latitude) first: only a URN or an opengis.net/def address follows EPSG's axis
/// order, `EPSG:4326` and the old `epsg.xml#4326` being east first.
fn system(name: Option<&str>) -> (Option<Crs>, Option<String>, bool) {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else { return (None, None, false) };
    let short = || Some(name.chars().take(80).collect::<String>());
    let name_ = crate::gml::horizontal(name);
    if crate::ogc::warp::is_crs84(name_) {
        return (Some(Crs::LonLat), None, false);
    }
    let Some(code) = crate::ogc::warp::epsg_of(name_) else { return (None, short(), false) };
    let upper = name.to_ascii_uppercase();
    let ordered = upper.starts_with("URN:") || upper.contains("OPENGIS.NET/DEF/CRS");
    let crs = Crs::from_epsg(code);
    let north = ordered && u16::try_from(code).ok().and_then(epsg_north_first).unwrap_or(false);
    (crs, short().filter(|_| crs.is_none()), north)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(srs: &str, pos: &str, col: &str, row: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><gml:FeatureCollection xmlns:gml="http://www.opengis.net/gml"><gml:boundedBy><gml:Null>withheld</gml:Null></gml:boundedBy><gml:RectifiedGrid dimension="2"><gml:origin><gml:Point srsName="{srs}"><gml:pos>{pos}</gml:pos></gml:Point></gml:origin><gml:offsetVector srsName="{srs}">{col}</gml:offsetVector><gml:offsetVector srsName="{srs}">{row}</gml:offsetVector></gml:RectifiedGrid></gml:FeatureCollection>"#
        )
    }

    fn placed(gml: &str, size: (u32, u32)) -> Result<Place> {
        find(None, Some(gml), size, None).place(size, None).map(|(p, _)| p.unwrap())
    }

    /// The grid of a Sentinel-2 tile at 60 m: its origin is the first pixel's centre.
    #[test]
    fn a_sentinel_2_grid_starts_half_a_pixel_before_its_origin() {
        let p = placed(&grid("urn:ogc:def:crs:EPSG::32632", "300030 5000010", "60 0", "0 -60"), (1830, 1830)).unwrap();
        assert_eq!(p.affine, [300_000.0, 60.0, 0.0, 5_000_040.0, 0.0, -60.0]);
        assert_eq!((p.crs, p.notes.len()), (Crs::Epsg(32632), 0));
    }

    /// The axis order follows the name's form, and a grid's own steps win over a name they contradict.
    #[test]
    fn axes_follow_the_name_and_the_grid() {
        let want = [10.0, 0.1, 0.0, 46.0, 0.0, -0.1];
        let near = |p: &Place| p.affine.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-9);
        // Latitude first, as the URN says.
        let p = placed(&grid("urn:ogc:def:crs:EPSG::4326", "45.95 10.05", "0 0.1", "-0.1 0"), (10, 10)).unwrap();
        assert!(near(&p) && p.notes.is_empty(), "{p:?}");
        // The short name is longitude first.
        let p = placed(&grid("EPSG:4326", "10.05 45.95", "0.1 0", "0 -0.1"), (10, 10)).unwrap();
        assert!(near(&p) && p.notes.is_empty(), "{p:?}");
        // The URN over a grid written longitude first: read as written, and said.
        let p = placed(&grid("urn:ogc:def:crs:EPSG::4326", "10.05 45.95", "0.1 0", "0 -0.1"), (10, 10)).unwrap();
        assert!(near(&p) && p.notes.iter().any(|n| n.contains("east first")), "{p:?}");
        // A projected system that is north first.
        let p = placed(&grid("http://www.opengis.net/def/crs/EPSG/0/3035", "2999995 4000005", "0 10", "-10 0"), (10, 10)).unwrap();
        assert_eq!(p.affine, [4_000_000.0, 10.0, 0.0, 3_000_000.0, 0.0, -10.0]);
    }

    #[test]
    fn an_envelope_places_a_picture_and_says_so() {
        let gml = r#"<g xmlns:gml="http://www.opengis.net/gml"><gml:Envelope srsName="urn:ogc:def:crs:EPSG::4326"><gml:lowerCorner>45 10</gml:lowerCorner><gml:upperCorner>46 12</gml:upperCorner></gml:Envelope></g>"#;
        let p = placed(gml, (200, 100)).unwrap();
        assert_eq!(p.affine, [10.0, 0.01, 0.0, 46.0, 0.0, -0.01]);
        assert!(p.notes.iter().any(|n| n.contains("envelope")));
    }

    /// A system that isn't given is assumed only for degrees, and said; one that isn't known is
    /// refused with the way out, or read in the system given.
    #[test]
    fn a_missing_system_is_assumed_or_refused() {
        let plain = grid("", "10.05 45.95", "0.1 0", "0 -0.1");
        let p = placed(&plain, (10, 10)).unwrap();
        assert!(p.assumed && p.crs == Crs::LonLat);
        assert!(p.notes.iter().any(|n| n.loss == Some(LossCode::AssumedCrs)));
        let metres = grid("", "300030 5000010", "60 0", "0 -60");
        assert!(placed(&metres, (10, 10)).unwrap_err().to_string().contains("give \"crs\""));
        let unknown = grid("urn:ogc:def:crs:EPSG::999999", "10.05 45.95", "0.1 0", "0 -0.1");
        assert!(placed(&unknown, (10, 10)).unwrap_err().to_string().contains("999999"));
        let (p, _) = find(None, Some(&metres), (10, 10), None).place((10, 10), Some(Crs::Epsg(32632))).unwrap();
        assert!(p.is_some_and(|p| p.given && p.crs == Crs::Epsg(32632)));
    }

    /// A box that can't be read is said and the next is used; no box places nothing.
    #[test]
    fn damaged_boxes_are_said() {
        let gml = grid("urn:ogc:def:crs:EPSG::32632", "300030 5000010", "60 0", "0 -60");
        let (p, notes) = find(Some(b"not a tiff"), Some(&gml), (10, 10), None).place((10, 10), None).unwrap();
        assert!(p.is_some() && notes.iter().any(|n| n.loss == Some(LossCode::DroppedGeoreference)));
        for bad in ["<a", "<a><RectifiedGrid/></a>", &grid("EPSG:4326", "x y", "0.1 0", "0 -0.1"), &grid("EPSG:4326", "1 1", "0 0", "0 0")] {
            let (p, notes) = find(None, Some(bad), (10, 10), None).place((10, 10), None).unwrap();
            assert!(p.is_none() && notes.len() == 1, "{bad}: {notes:?}");
        }
        let (p, notes) = find(None, None, (10, 10), None).place((10, 10), None).unwrap();
        assert!(p.is_none() && notes.is_empty());
    }
}
