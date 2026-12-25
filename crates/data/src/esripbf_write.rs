//! Writes ArcGIS feature-service query answers as protocol buffers (`f=pbf`), the other way
//! round to [`crate::esripbf`], which reads them: features, a count, object ids, or an extent.
//!
//! Written from Esri's published description of the format, `FeatureCollection.proto` in
//! <https://github.com/Esri/arcgis-pbf> (Apache-2.0). Coordinates are whole numbers on the grid
//! of a [`Grid`], from its upper or lower left corner, each vertex as its difference from the one before,
//! starting over at each part.

use crate::esrijson::{EsriType, esri_rings};
use crate::raster::Crs;
use crate::{Geometry, GeometryType};
use rustgis_geom::{Coord, Extent};

/// The grid an answer's coordinates are rounded to: `x = left + step * column`,
/// `y = top - step * row`, or `y = top + step * row` from the lower left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub left: f64,
    /// Where rows count from: the bottom, from the lower left corner.
    pub top: f64,
    pub step: f64,
    pub lower_left: bool,
}

impl Grid {
    /// A grid fine enough to lose nothing that matters, for an answer that asked for none: a
    /// ten-thousandth of a millimetre, or as many degrees.
    pub fn fine(crs: Crs) -> Grid {
        let step = if crs.is_geographic() { 1e-12 } else { 1e-7 };
        Grid { left: 0.0, top: 0.0, step, lower_left: false }
    }

    /// The column and row of a place, if they are numbers the format holds.
    pub fn cell(self, c: Coord) -> Option<(i64, i64)> {
        let at = |n: f64| (n.is_finite() && n.abs() < 9.0e18).then(|| n.round() as i64);
        let down = if self.lower_left { c.y - self.top } else { self.top - c.y };
        Some((at((c.x - self.left) / self.step)?, at(down / self.step)?))
    }
}

/// One field of an answer.
#[derive(Clone, Debug)]
pub struct OutField {
    pub name: String,
    pub alias: String,
    pub ty: EsriType,
}

/// One value of an answer; a date is in milliseconds since 1970 (UTC).
#[derive(Clone, Debug, PartialEq)]
pub enum OutValue {
    Null,
    Int(i64),
    Double(f64),
    Text(String),
}

/// What an answer of features says besides them.
#[derive(Clone, Debug)]
pub struct Head {
    pub object_id_field: String,
    pub global_id_field: String,
    pub geometry_type: GeometryType,
    /// A point layer whose features may have several points.
    pub multipoint: bool,
    pub crs: Crs,
    pub fields: Vec<OutField>,
    pub exceeded_transfer_limit: bool,
    /// `None` when no geometry was asked for.
    pub grid: Option<Grid>,
}

/// What was left out while writing, for the server to say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Polygon rings with no area, or none left once rounded to the grid.
    pub rings: usize,
    /// Geometries with a place the grid can't hold.
    pub geometries: usize,
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn uint(out: &mut Vec<u8>, field: u64, v: u64) {
    varint(out, field << 3);
    varint(out, v);
}

fn double(out: &mut Vec<u8>, field: u64, v: f64) {
    varint(out, (field << 3) | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
    varint(out, (field << 3) | 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// The answer around one kind of result (`FeatureCollectionPBuffer.queryResult`).
fn answer(kind: u64, result: &[u8]) -> Vec<u8> {
    let (mut query, mut out) = (Vec::with_capacity(result.len() + 8), Vec::with_capacity(result.len() + 16));
    bytes(&mut query, kind, result);
    bytes(&mut out, 2, &query);
    out
}

fn spatial_reference(crs: Crs) -> Vec<u8> {
    let mut out = Vec::new();
    match crate::esrijson::wkid(crs) {
        Some((wkid, latest)) => {
            uint(&mut out, 1, u64::from(wkid));
            uint(&mut out, 2, u64::from(latest));
        }
        None => bytes(&mut out, 5, crs.definition_text().as_bytes()),
    }
    out
}

/// How many features there are.
pub fn count(n: u64) -> Vec<u8> {
    let mut result = Vec::new();
    uint(&mut result, 1, n);
    answer(2, &result)
}

/// The object ids of the features, in order.
pub fn object_ids(field: &str, ids: &[i64]) -> Vec<u8> {
    let (mut result, mut packed) = (Vec::new(), Vec::new());
    bytes(&mut result, 1, field.as_bytes());
    for &id in ids {
        varint(&mut packed, id.max(0) as u64);
    }
    bytes(&mut result, 3, &packed);
    answer(3, &result)
}

/// The box around the features, and how many there are.
pub fn extent_and_count(extent: &Extent, crs: Crs, n: u64) -> Vec<u8> {
    let (mut result, mut envelope) = (Vec::new(), Vec::new());
    let limits = if extent.is_empty() { [f64::NAN; 4] } else { [extent.min_x, extent.min_y, extent.max_x, extent.max_y] };
    for (field, v) in (1..).zip(limits) {
        double(&mut envelope, field, v);
    }
    bytes(&mut envelope, 5, &spatial_reference(crs));
    bytes(&mut result, 1, &envelope);
    uint(&mut result, 2, n);
    answer(4, &result)
}

/// An answer of features, written as they come.
pub struct Writer {
    head: Head,
    result: Vec<u8>,
    left_out: LeftOut,
}

impl Writer {
    pub fn new(head: Head) -> Writer {
        let mut result = Vec::new();
        bytes(&mut result, 1, head.object_id_field.as_bytes());
        if !head.global_id_field.is_empty() {
            bytes(&mut result, 3, head.global_id_field.as_bytes());
        }
        uint(&mut result, 7, geometry_number(head.geometry_type, head.multipoint));
        bytes(&mut result, 8, &spatial_reference(head.crs));
        if head.exceeded_transfer_limit {
            uint(&mut result, 9, 1);
        }
        if let Some(grid) = head.grid {
            let (mut transform, mut scale, mut translate) = (Vec::new(), Vec::new(), Vec::new());
            double(&mut scale, 1, grid.step);
            double(&mut scale, 2, grid.step);
            double(&mut translate, 1, grid.left);
            double(&mut translate, 2, grid.top);
            if grid.lower_left {
                uint(&mut transform, 1, 1);
            }
            bytes(&mut transform, 2, &scale);
            bytes(&mut transform, 3, &translate);
            bytes(&mut result, 12, &transform);
        }
        for f in &head.fields {
            let mut field = Vec::new();
            bytes(&mut field, 1, f.name.as_bytes());
            uint(&mut field, 2, f.ty as u64);
            bytes(&mut field, 3, f.alias.as_bytes());
            bytes(&mut result, 13, &field);
        }
        Writer { head, result, left_out: LeftOut::default() }
    }

    /// Adds a feature: one value for each field, in order (one missing is null), and its geometry
    /// in the answer's coordinate system.
    pub fn feature(&mut self, values: &[OutValue], geometry: Option<&Geometry>) {
        let mut feature = Vec::new();
        for (field, v) in self.head.fields.iter().zip(values.iter().map(Some).chain(std::iter::repeat(None))) {
            let mut value = Vec::new();
            match v {
                None | Some(OutValue::Null) => {}
                Some(OutValue::Int(n)) => match field.ty {
                    EsriType::Oid => uint(&mut value, 5, (*n).max(0) as u64),
                    EsriType::SmallInteger | EsriType::Integer => uint(&mut value, 4, zigzag(*n)),
                    EsriType::Double => double(&mut value, 3, *n as f64),
                    _ => uint(&mut value, 6, *n as u64),
                },
                Some(OutValue::Double(n)) => double(&mut value, 3, *n),
                Some(OutValue::Text(t)) => bytes(&mut value, 1, t.as_bytes()),
            }
            bytes(&mut feature, 1, &value);
        }
        if let (Some(grid), Some(g)) = (self.head.grid, geometry) {
            match self.geometry(grid, g) {
                Some(shape) => bytes(&mut feature, 2, &shape),
                None => self.left_out.geometries += 1,
            }
        }
        bytes(&mut self.result, 15, &feature);
    }

    /// The geometry on the grid. Vertices that round to the one before are left out: that is what
    /// a grid is asked for. A line or ring rounded to nothing goes with them.
    fn geometry(&mut self, grid: Grid, g: &Geometry) -> Option<Vec<u8>> {
        let rings;
        let (parts, least): (Vec<&[Coord]>, usize) = match g {
            Geometry::Point(c) => (vec![std::slice::from_ref(c)], 1),
            Geometry::MultiPoint(points) => (vec![points], 1),
            Geometry::Line(parts) => (parts.iter().map(Vec::as_slice).collect(), 2),
            Geometry::Polygon(polygons) => {
                let flat;
                (rings, flat) = esri_rings(polygons);
                self.left_out.rings += flat;
                (rings.iter().map(Vec::as_slice).collect(), 4)
            }
        };
        let is_points = matches!(g, Geometry::Point(_) | Geometry::MultiPoint(_));
        let (mut lengths, mut coords) = (Vec::new(), Vec::new());
        for part in &parts {
            let mut cells: Vec<(i64, i64)> = Vec::with_capacity(part.len());
            for c in *part {
                let cell = grid.cell(*c)?;
                if is_points || cells.last() != Some(&cell) {
                    cells.push(cell);
                }
            }
            if cells.len() < least {
                self.left_out.rings += usize::from(least == 4);
                continue;
            }
            varint(&mut lengths, cells.len() as u64);
            let (mut x, mut y) = (0i64, 0i64);
            for (cx, cy) in cells {
                varint(&mut coords, zigzag(cx.wrapping_sub(x)));
                varint(&mut coords, zigzag(cy.wrapping_sub(y)));
                (x, y) = (cx, cy);
            }
        }
        let mut out = Vec::new();
        uint(&mut out, 1, geometry_number(self.head.geometry_type, self.head.multipoint));
        bytes(&mut out, 2, &lengths);
        bytes(&mut out, 3, &coords);
        Some(out)
    }

    /// The bytes so far, for a server that bounds its answers.
    pub fn size(&self) -> usize {
        self.result.len()
    }

    /// The answer, and what was left out of it.
    pub fn finish(self) -> (Vec<u8>, LeftOut) {
        (answer(1, &self.result), self.left_out)
    }
}

/// The format's number for a geometry type (`GeometryType`).
fn geometry_number(ty: GeometryType, multipoint: bool) -> u64 {
    match ty {
        GeometryType::Point => u64::from(multipoint),
        GeometryType::Polyline => 2,
        GeometryType::Polygon => 3,
        GeometryType::None => 127,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Value;

    fn head(geometry_type: GeometryType, crs: Crs, grid: Grid) -> Head {
        let field = |name: &str, ty| OutField { name: name.into(), alias: name.into(), ty };
        Head {
            object_id_field: "OBJECTID".into(),
            global_id_field: String::new(),
            geometry_type,
            multipoint: false,
            crs,
            fields: vec![
                field("OBJECTID", EsriType::Oid),
                field("name", EsriType::String),
                field("n", EsriType::Integer),
                field("d", EsriType::Double),
            ],
            exceeded_transfer_limit: true,
            grid: Some(grid),
        }
    }

    #[test]
    fn what_is_written_reads_back_with_the_reader() {
        let mut w = Writer::new(head(GeometryType::Polyline, Crs::LonLat, Grid::fine(Crs::LonLat)));
        let line = Geometry::Line(vec![
            vec![Coord { x: -68.914_176_814, y: 42.8 }, Coord { x: 10.0, y: -3.25 }],
            vec![Coord { x: 1.0, y: 1.0 }, Coord { x: 2.0, y: 2.0 }],
        ]);
        w.feature(&[OutValue::Int(7), OutValue::Text("é".into()), OutValue::Int(-5), OutValue::Double(0.1)], Some(&line));
        w.feature(&[OutValue::Int(8), OutValue::Null, OutValue::Null, OutValue::Null], None);
        let (bytes, left) = w.finish();
        assert_eq!(left, LeftOut::default());
        assert!(crate::esripbf::is_esripbf(&bytes));
        let page = crate::esripbf::read_page(&bytes, "t").unwrap();
        assert!(page.exceeded_transfer_limit);
        assert_eq!(page.object_id_field, Some(0));
        let row = page.dataset.features.row(0).unwrap();
        let values: Vec<Value> = row.values().map(|v| v.to_value()).collect();
        assert_eq!(values, [Value::Int(7), Value::Text("é".into()), Value::Int(-5), Value::Float(0.1)]);
        let mut worst = 0f64;
        let (mut want, mut got) = (Vec::new(), Vec::new());
        line.for_each_coord(|c| want.push(c));
        row.geometry().unwrap().for_each_coord(|c| got.push(c));
        assert_eq!(want.len(), got.len());
        for (a, b) in want.iter().zip(&got) {
            worst = worst.max((a.x - b.x).abs()).max((a.y - b.y).abs());
        }
        assert!(worst < 1e-11, "{worst}");
        assert!(page.dataset.features.row(1).unwrap().geometry().is_none());
    }

    #[test]
    fn a_coarse_grid_drops_repeated_vertices_and_counts_rings_that_vanish() {
        let square = |x: f64, s: f64| -> Vec<Coord> {
            [[0.0, 0.0], [s, 0.0], [s, s], [0.0, s], [0.0, 0.0]].iter().map(|p| Coord { x: x + p[0], y: p[1] }).collect()
        };
        let mut w =
            Writer::new(head(GeometryType::Polygon, Crs::WebMercator, Grid { left: 0.0, top: 100.0, step: 10.0, lower_left: false }));
        w.feature(&[OutValue::Int(1)], Some(&Geometry::Polygon(vec![vec![square(0.0, 50.0)], vec![square(80.0, 1.0)]])));
        let (bytes, left) = w.finish();
        assert_eq!(left, LeftOut { rings: 1, geometries: 0 });
        let page = crate::esripbf::read_page(&bytes, "t").unwrap();
        assert_eq!(page.dataset.features.row(0).unwrap().geometry().unwrap().coord_count(), 5);
    }

    #[test]
    fn a_grid_from_the_lower_left_reads_back() {
        let grid = Grid { left: 5.0, top: -20.0, step: 0.5, lower_left: true };
        let mut w = Writer::new(head(GeometryType::Point, Crs::LonLat, grid));
        w.feature(&[OutValue::Int(1)], Some(&Geometry::Point(Coord { x: 7.0, y: 1.5 })));
        let page = crate::esripbf::read_page(&w.finish().0, "t").unwrap();
        assert_eq!(page.dataset.features.geometry(0), Some(&Geometry::Point(Coord { x: 7.0, y: 1.5 })));
    }

    #[test]
    fn a_place_that_is_no_number_leaves_the_geometry_out() {
        let mut w = Writer::new(head(GeometryType::Point, Crs::LonLat, Grid::fine(Crs::LonLat)));
        w.feature(&[OutValue::Int(1)], Some(&Geometry::Point(Coord { x: f64::NAN, y: 1.0 })));
        assert_eq!(w.finish().1, LeftOut { rings: 0, geometries: 1 });
    }

    #[test]
    fn counts_and_ids_are_told_from_features() {
        for bytes in [count(5), object_ids("OBJECTID", &[1, 300]), extent_and_count(&Extent::default(), Crs::LonLat, 0)] {
            assert!(crate::esripbf::is_esripbf(&bytes));
            assert!(crate::esripbf::read_page(&bytes, "t").is_err());
        }
    }
}
