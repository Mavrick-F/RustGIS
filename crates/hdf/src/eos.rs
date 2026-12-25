//! HDF-EOS, NASA's rules for grids and swaths in HDF4 and HDF5 files: where a grid lies on the
//! Earth, and how a swath's coordinates go with its data. A file keeps them as text, its
//! "structural metadata".

use std::fmt::Write;

use crate::netcdf::{File, Selection, Values};
use crate::{Control, Error, Result, Source};

/// The structural metadata of one file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Eos {
    pub grids: Vec<Grid>,
    pub swaths: Vec<Swath>,
    /// What was left out, assumed or looks wrong.
    pub notes: Vec<String>,
}

/// Values on an even grid of a map projection.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    pub name: String,
    /// The number of columns and of rows.
    pub size: (u64, u64),
    /// The outer corners, in metres, or in degrees for a grid of longitudes and latitudes.
    pub upper_left: (f64, f64),
    pub lower_right: (f64, f64),
    pub projection: Projection,
    pub origin: Corner,
    /// Whether each value is about the middle of its cell. If not, it is about the corner at the
    /// origin. The grid covers the same place either way.
    pub at_center: bool,
    pub dimensions: Vec<Dimension>,
    pub fields: Vec<Field>,
}

/// The corner of a grid that its first value is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    UpperLeft,
    UpperRight,
    LowerLeft,
    LowerRight,
}

/// A projection of the General Cartographic Transformation Package (GCTP).
#[derive(Debug, Clone, PartialEq)]
pub struct Projection {
    /// GCTP's number, such as 16 for sinusoidal.
    pub code: i32,
    /// The zone of a UTM or State Plane grid, negative in the south.
    pub zone: Option<i32>,
    /// GCTP's number of the ellipsoid.
    pub sphere: i32,
    /// The 13 parameters as the file has them, with angles as DDDMMMSSS.SS.
    pub parameters: [f64; 13],
}

/// Values along the track of a satellite, with coordinates for some or all of them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Swath {
    pub name: String,
    pub dimensions: Vec<Dimension>,
    pub maps: Vec<DimensionMap>,
    pub geolocation: Vec<Field>,
    pub data: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dimension {
    pub name: String,
    /// None for one that can grow.
    pub size: Option<u64>,
}

/// Which values a swath's coordinates belong to: along `data`, coordinate `n` is that of value
/// `offset + n * increment`. With a negative increment each value has several coordinates:
/// value `n` has coordinate `-offset - n * increment`, where the offset is negative or zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DimensionMap {
    pub geolocation: String,
    pub data: String,
    pub offset: i64,
    pub increment: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    /// The type as the file names it, such as `DFNT_INT16`.
    pub datatype: String,
    /// The names of its dimensions, slowest first.
    pub dimensions: Vec<String>,
}

/// A variable that is a grid's field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed<'a> {
    pub grid: &'a Grid,
    /// Which of the variable's dimensions are the columns and the rows.
    pub x: usize,
    pub y: usize,
}

const MAX_TEXT: usize = 1 << 24;
const MAX_DEPTH: usize = 32;

impl Eos {
    /// The structural metadata of an open HDF4 or HDF5 file, or none when it isn't HDF-EOS.
    pub fn read(src: &dyn Source, file: &File) -> Result<Option<Self>> {
        const NAME: &str = "StructMetadata.";
        let mut parts: Vec<(u32, String)> = Vec::new();
        for attribute in file.attributes() {
            if let (Some(n), Some(text)) = (attribute.name.strip_prefix(NAME).and_then(|n| n.parse().ok()), attribute.values.text()) {
                parts.push((n, text.into_owned()));
            }
        }
        for (index, variable) in file.variables.iter().enumerate() {
            let Some(n) = variable.path.strip_prefix("HDFEOS INFORMATION/").and_then(|n| n.strip_prefix(NAME)?.parse().ok()) else {
                continue;
            };
            let control = Control { max_bytes: MAX_TEXT as u64, ..Control::default() };
            let text = match file.read(src, index, &Selection::all(&variable.shape), &control)? {
                Values::String(texts) => texts.into_iter().flatten().collect(),
                values => values.text().map(|t| t.into_owned()).unwrap_or_default(),
            };
            parts.push((n, text));
        }
        if parts.is_empty() {
            return Ok(None);
        }
        // A long text goes on in the next part, wherever it was cut.
        parts.sort_by_key(|p| p.0);
        let text: String = parts.iter().map(|p| p.1.trim_end_matches('\0')).collect();
        if text.len() > MAX_TEXT {
            return Err(Error::TooLarge(format!("{} bytes of HDF-EOS metadata", text.len())));
        }
        Ok(Some(Self::parse(&text)))
    }

    /// Takes structural metadata apart. Parts that are wrong are left out with a note.
    pub fn parse(text: &str) -> Self {
        let mut out = Self::default();
        let root = Node::parse(text, &mut out.notes);
        for node in root.children_of("GridStructure") {
            match Grid::from_node(node, &mut out.notes) {
                Ok(grid) => out.grids.push(grid),
                Err(what) => out.notes.push(format!("the grid \"{}\" was left out: {what}", node.text("GridName"))),
            }
        }
        out.swaths = root.children_of("SwathStructure").map(Swath::from_node).collect();
        for (group, what) in [("PointStructure", "point collections"), ("ZaStructure", "zonal averages")] {
            let count = root.children_of(group).count();
            if count > 0 {
                out.notes.push(format!("{count} {what} were left out"));
            }
        }
        out
    }

    /// The grid a variable is a field of.
    pub fn grid_of(&self, file: &File, variable: usize) -> Option<Placed<'_>> {
        let path = &file.variables.get(variable)?.path;
        self.grids.iter().find_map(|grid| {
            let field = grid.fields.iter().find(|f| is_field(path, &grid.name, "Data Fields", &f.name))?;
            let at = |name: &str| field.dimensions.iter().position(|d| d == name);
            Some(Placed { grid, x: at("XDim")?, y: at("YDim")? })
        })
    }

    /// The swath a variable is a field of, and the field.
    pub fn swath_of(&self, file: &File, variable: usize) -> Option<(&Swath, &Field)> {
        let path = &file.variables.get(variable)?.path;
        self.swaths.iter().find_map(|swath| {
            let find = |fields: &'_ [Field], group: &str| fields.iter().position(|f| is_field(path, &swath.name, group, &f.name));
            let field = find(&swath.data, "Data Fields").and_then(|n| swath.data.get(n));
            let field = field.or_else(|| find(&swath.geolocation, "Geolocation Fields").and_then(|n| swath.geolocation.get(n)));
            field.map(|f| (swath, f))
        })
    }
}

/// Whether a path ends in a structure's name, the name of a group in it, and a field's.
fn is_field(path: &str, structure: &str, group: &str, field: &str) -> bool {
    let rest = path.strip_suffix(field).and_then(|p| p.strip_suffix('/')).and_then(|p| p.strip_suffix(group));
    let rest = rest.and_then(|p| p.strip_suffix('/')).and_then(|p| p.strip_suffix(structure));
    rest.is_some_and(|p| p.is_empty() || p.ends_with('/'))
}

impl Grid {
    /// Turns columns and rows into places: `x = t[0] + column * t[1]` and `y = t[3] + row * t[5]`
    /// give the corner of the cell nearest the grid's origin; `t[2]` and `t[4]` are 0. In metres,
    /// or degrees.
    pub fn geo_transform(&self) -> [f64; 6] {
        let ((left, top), (right, bottom)) = (self.upper_left, self.lower_right);
        let (width, height) = ((right - left) / self.size.0 as f64, (bottom - top) / self.size.1 as f64);
        let (x, width) = match self.origin {
            Corner::UpperLeft | Corner::LowerLeft => (left, width),
            Corner::UpperRight | Corner::LowerRight => (right, -width),
        };
        let (y, height) = match self.origin {
            Corner::UpperLeft | Corner::UpperRight => (top, height),
            Corner::LowerLeft | Corner::LowerRight => (bottom, -height),
        };
        [x, width, 0.0, y, 0.0, height]
    }

    fn from_node(node: &Node, notes: &mut Vec<String>) -> std::result::Result<Self, String> {
        let name = node.text("GridName");
        let size = |key: &str| node.value(key).and_then(|v| v.parse().ok()).filter(|&n: &u64| n > 0);
        let (Some(columns), Some(rows)) = (size("XDim"), size("YDim")) else { return Err("it doesn't say its size".into()) };
        let projection = Projection::from_node(node)?;
        // NASA's library then goes by the number, but the axes are what the writer spelled out.
        if let (Some(own), Some(table)) = (projection.axes(), projection.table_axes())
            && (own.0 - table.0).abs().max((own.1 - table.1).abs()) > 1.0
        {
            notes.push(format!("the grid \"{name}\" has both axes and the number of another ellipsoid: the axes are used"));
        }
        let corner = |key: &str, whole: (f64, f64)| match node.value(key) {
            Some(value) if value != "DEFAULT" => {
                match list(value).iter().map(|n| n.parse().ok()).collect::<Vec<Option<f64>>>().as_slice() {
                    &[Some(x), Some(y)] if x.is_finite() && y.is_finite() => Ok((x, y)),
                    _ => Err(format!("its corner is \"{value}\"")),
                }
            }
            // The whole Earth, which only longitudes and latitudes can cover.
            _ if projection.code == Projection::GEOGRAPHIC => Ok(whole),
            _ => Err("it doesn't say where its corners are".into()),
        };
        let mut upper_left = corner("UpperLeftPointMtrs", (-180_000_000.0, 90_000_000.0))?;
        let mut lower_right = corner("LowerRightMtrs", (180_000_000.0, -90_000_000.0))?;
        if projection.code == Projection::GEOGRAPHIC {
            let all = [upper_left.0, upper_left.1, lower_right.0, lower_right.1];
            // Some programs write degrees as they are. As packed angles these would all be within
            // a few minutes of 0.
            if all.iter().all(|n| n.abs() <= 360.0) {
                notes.push(format!("the corners of the grid \"{name}\" are taken for plain degrees"));
            } else {
                let point = |(x, y)| Some((degrees(x)?, degrees(y)?));
                (upper_left, lower_right) = point(upper_left).zip(point(lower_right)).ok_or("its corners aren't angles")?;
            }
        }
        let origin = match node.value("GridOrigin").unwrap_or("HDFE_GD_UL") {
            "HDFE_GD_UL" | "HE5_HDFE_GD_UL" => Corner::UpperLeft,
            "HDFE_GD_UR" | "HE5_HDFE_GD_UR" => Corner::UpperRight,
            "HDFE_GD_LL" | "HE5_HDFE_GD_LL" => Corner::LowerLeft,
            "HDFE_GD_LR" | "HE5_HDFE_GD_LR" => Corner::LowerRight,
            other => return Err(format!("its origin is \"{other}\"")),
        };
        if origin != Corner::UpperLeft {
            // Of NASA's library, the functions that find a region go by this corner, and those that
            // find a cell start at the upper left all the same.
            let corner = match origin {
                Corner::UpperLeft | Corner::UpperRight => "upper right",
                Corner::LowerLeft => "lower left",
                Corner::LowerRight => "lower right",
            };
            notes.push(format!(
                "the grid \"{name}\" may be mirrored: its first value is taken to be at the {corner}, as the file says, but some programs write it at the upper left all the same"
            ));
        }
        // The middle is what the library assumes when a file doesn't say.
        let at_center = !node.value("PixelRegistration").is_some_and(|v| v.ends_with("CORNER"));
        let (dimensions, fields) = (node.dimensions(), node.fields("DataField", "DataFieldName"));
        Ok(Self { name, size: (columns, rows), upper_left, lower_right, projection, origin, at_center, dimensions, fields })
    }
}

/// An angle packed as DDDMMMSSS.SS, in degrees.
fn degrees(packed: f64) -> Option<f64> {
    let size = packed.abs();
    let (whole, rest) = ((size / 1e6).trunc(), size % 1e6);
    let (minutes, seconds) = ((rest / 1e3).trunc(), rest % 1e3);
    let fits = size.is_finite() && whole <= 360.0 && minutes < 60.0 && seconds < 60.0;
    fits.then(|| (whole + minutes / 60.0 + seconds / 3600.0).copysign(packed))
}

/// The projections by GCTP's number, with the name after `GCTP_` in a file.
const PROJECTIONS: &[(i32, &str)] = &[
    (0, "GEO"),
    (1, "UTM"),
    (2, "SPCS"),
    (3, "ALBERS"),
    (4, "LAMCC"),
    (5, "MERCAT"),
    (6, "PS"),
    (7, "POLYC"),
    (8, "EQUIDC"),
    (9, "TM"),
    (10, "STEREO"),
    (11, "LAMAZ"),
    (12, "AZMEQD"),
    (13, "GNOMON"),
    (14, "ORTHO"),
    (15, "GVNSP"),
    (16, "SNSOID"),
    (17, "EQRECT"),
    (18, "MILLER"),
    (19, "VGRINT"),
    (20, "HOM"),
    (21, "ROBIN"),
    (22, "SOM"),
    (23, "ALASKA"),
    (24, "GOOD"),
    (25, "MOLL"),
    (26, "IMOLL"),
    (27, "HAMMER"),
    (28, "WAGIV"),
    (29, "WAGVII"),
    (30, "OBLEQA"),
    (31, "ISINUS1"),
    (97, "CEA"),
    (98, "BCEA"),
    (99, "ISINUS"),
];

/// The semi-axes of GCTP's ellipsoids, by number.
const SPHERES: &[(f64, f64)] = &[
    (6_378_206.4, 6_356_583.8),
    (6_378_249.145, 6_356_514.869_55),
    (6_377_397.155, 6_356_078.962_84),
    (6_378_157.5, 6_356_772.2),
    (6_378_388.0, 6_356_911.946_13),
    (6_378_135.0, 6_356_750.519_915),
    (6_377_276.345_2, 6_356_075.413_3),
    (6_378_145.0, 6_356_759.769_356),
    (6_378_137.0, 6_356_752.314_14),
    (6_377_563.396, 6_356_256.91),
    (6_377_304.063, 6_356_103.039),
    (6_377_340.189, 6_356_034.448),
    (6_378_137.0, 6_356_752.314_245),
    (6_378_155.0, 6_356_773.320_5),
    (6_378_160.0, 6_356_774.719),
    (6_378_245.0, 6_356_863.018_8),
    (6_378_270.0, 6_356_794.343_479),
    (6_378_166.0, 6_356_784.283_666),
    (6_378_150.0, 6_356_768.337_303),
    (6_370_997.0, 6_370_997.0),
    (6_371_228.0, 6_371_228.0),
    (6_371_007.181, 6_371_007.181),
];

impl Projection {
    const GEOGRAPHIC: i32 = 0;

    fn from_node(node: &Node) -> std::result::Result<Self, String> {
        let name = node.value("Projection").ok_or("it doesn't say its projection")?;
        let short = name.trim_start_matches("HE5_").trim_start_matches("GCTP_");
        let Some(&(code, _)) = PROJECTIONS.iter().find(|(_, n)| *n == short) else {
            return Err(format!("its projection is \"{name}\""));
        };
        let number = |key: &str| node.value(key).and_then(|v| v.parse::<i32>().ok());
        let mut parameters = [0.0; 13];
        for (to, from) in parameters.iter_mut().zip(node.value("ProjParams").map(list).unwrap_or_default()) {
            *to =
                from.parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| format!("a parameter of its projection is \"{from}\""))?;
        }
        Ok(Self { code, zone: number("ZoneCode"), sphere: number("SphereCode").unwrap_or(0), parameters })
    }

    /// The name GCTP has for it, such as `SNSOID`.
    pub fn name(&self) -> &'static str {
        PROJECTIONS.iter().find(|p| p.0 == self.code).map_or("", |p| p.1)
    }

    fn parameter(&self, n: usize) -> f64 {
        self.parameters.get(n).copied().unwrap_or(0.0)
    }

    /// The semi-axes of the ellipsoid, or the radius of a sphere twice: those among the
    /// parameters, or else of the ellipsoid the file numbers.
    pub fn axes(&self) -> Option<(f64, f64)> {
        let (a, b) = (self.parameter(0), self.parameter(1));
        // For these the first parameters are something else.
        if a > 0.0 && !matches!(self.code, 1 | 2) {
            // Up to 1 it is the eccentricity squared, which some files write as a negative number.
            return Some(if b > 1.0 { (a, b) } else { (a, a * (1.0 - b.abs().min(1.0)).sqrt()) });
        }
        self.table_axes()
    }

    fn table_axes(&self) -> Option<(f64, f64)> {
        SPHERES.get(usize::try_from(self.sphere).ok()?).copied()
    }

    /// The coordinate system as a PROJ string, or none for the projections PROJ has no equal of,
    /// or whose parameters are wrong.
    pub fn proj(&self) -> Option<String> {
        let angle = |n: usize| degrees(self.parameter(n));
        let mut out = String::from("+proj=");
        let named = match self.code {
            0 => "longlat".to_owned(),
            1 => {
                let zone = self.zone.filter(|z| (1..=60).contains(&z.abs()))?;
                format!("utm +zone={}{}", zone.abs(), if zone < 0 { " +south" } else { "" })
            }
            3 | 4 => {
                let kind = if self.code == 3 { "aea" } else { "lcc" };
                format!("{kind} +lat_1={} +lat_2={} +lat_0={} +lon_0={}", angle(2)?, angle(3)?, angle(5)?, angle(4)?)
            }
            5 => format!("merc +lon_0={} +lat_ts={}", angle(4)?, angle(5)?),
            6 => {
                let scale = angle(5)?;
                format!("stere +lat_0={} +lat_ts={scale} +lon_0={}", if scale < 0.0 { -90 } else { 90 }, angle(4)?)
            }
            7 => format!("poly +lat_0={} +lon_0={}", angle(5)?, angle(4)?),
            8 => {
                let second = if self.parameter(8) == 0.0 { angle(2)? } else { angle(3)? };
                format!("eqdc +lat_1={} +lat_2={second} +lat_0={} +lon_0={}", angle(2)?, angle(5)?, angle(4)?)
            }
            9 => format!("tmerc +k={} +lat_0={} +lon_0={}", self.parameter(2), angle(5)?, angle(4)?),
            10..=14 => {
                let kind = ["stere", "laea", "aeqd", "gnom", "ortho"].get(usize::try_from(self.code - 10).ok()?)?;
                format!("{kind} +lat_0={} +lon_0={}", angle(5)?, angle(4)?)
            }
            15 => format!("nsper +h={} +lat_0={} +lon_0={}", self.parameter(2), angle(5)?, angle(4)?),
            16 => format!("sinu +lon_0={}", angle(4)?),
            17 => format!("eqc +lat_ts={} +lon_0={}", angle(5)?, angle(4)?),
            18 => format!("mill +lon_0={}", angle(4)?),
            19 => format!("vandg +lon_0={}", angle(4)?),
            24 => "igh".to_owned(),
            25 => format!("moll +lon_0={}", angle(4)?),
            27 => format!("hammer +lon_0={}", angle(4)?),
            28 => format!("wag4 +lon_0={}", angle(4)?),
            29 => format!("wag7 +lon_0={}", angle(4)?),
            97 | 98 => format!("cea +lat_ts={} +lon_0={}", angle(5)?, angle(4)?),
            // State Plane has a table of zones, GCTP's Robinson is of another scale than PROJ's, and
            // the others have no equal or more than one form.
            _ => return None,
        };
        out.push_str(&named);
        let (a, b) = self.axes()?;
        if self.code > 2 && self.code != 24 {
            for (key, n) in [("x_0", 6), ("y_0", 7)] {
                if self.parameter(n) != 0.0 {
                    let _ = write!(out, " +{key}={}", self.parameter(n));
                }
            }
        }
        if a == b {
            let _ = write!(out, " +R={a}");
        } else if (a, b) == (6_378_137.0, 6_356_752.314_245) {
            out.push_str(" +datum=WGS84");
        } else {
            let _ = write!(out, " +a={a} +b={b}");
        }
        if self.code != Self::GEOGRAPHIC {
            out.push_str(" +units=m");
        }
        out.push_str(" +no_defs");
        Some(out)
    }
}

impl Swath {
    fn from_node(node: &Node) -> Self {
        let maps = node.children_of("DimensionMap").map(|map| {
            let number = |key: &str| map.value(key).and_then(|v| v.parse().ok());
            DimensionMap {
                geolocation: map.text("GeoDimension"),
                data: map.text("DataDimension"),
                offset: number("Offset").unwrap_or(0),
                increment: number("Increment").unwrap_or(1),
            }
        });
        Self {
            name: node.text("SwathName"),
            dimensions: node.dimensions(),
            maps: maps.collect(),
            geolocation: node.fields("GeoField", "GeoFieldName"),
            data: node.fields("DataField", "DataFieldName"),
        }
    }

    /// How coordinates along the dimension `geolocation` go with values along `data`: one for each
    /// when they are the same dimension, and none when the file doesn't tell.
    pub fn map(&self, geolocation: &str, data: &str) -> Option<(i64, i64)> {
        if geolocation == data {
            return Some((0, 1));
        }
        self.maps.iter().find(|m| m.geolocation == geolocation && m.data == data).map(|m| (m.offset, m.increment))
    }
}

/// A group or object of the text: `KEY=VALUE` lines, and others inside it.
#[derive(Debug, Default)]
struct Node {
    name: String,
    values: Vec<(String, String)>,
    children: Vec<Node>,
}

impl Node {
    fn parse(text: &str, notes: &mut Vec<String>) -> Self {
        let mut open = vec![Self::default()];
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let mut wrong = 0;
        while let Some(line) = lines.next() {
            let Some((key, value)) = line.split_once('=') else {
                if line == "END" {
                    break;
                }
                wrong += 1;
                continue;
            };
            let mut value = value.trim().to_owned();
            // A list can go on over several lines.
            while value.starts_with('(') && !value.ends_with(')') {
                let Some(more) = lines.next() else { break };
                value.push_str(more);
            }
            match key.trim() {
                "GROUP" | "OBJECT" if open.len() >= MAX_DEPTH => wrong += 1,
                "GROUP" | "OBJECT" => open.push(Self { name: value, ..Self::default() }),
                "END_GROUP" | "END_OBJECT" => {
                    if open.last().is_some_and(|n| n.name != value) || open.len() < 2 {
                        wrong += 1;
                    } else if let (Some(done), Some(parent)) = (open.pop(), open.last_mut()) {
                        parent.children.push(done);
                    }
                }
                key => {
                    if let Some(node) = open.last_mut() {
                        node.values.push((key.to_owned(), value));
                    }
                }
            }
        }
        // What was never closed still counts.
        wrong += open.len() - 1;
        while open.len() > 1 {
            if let (Some(done), Some(parent)) = (open.pop(), open.last_mut()) {
                parent.children.push(done);
            }
        }
        if wrong > 0 {
            notes.push(format!("{wrong} lines of the HDF-EOS metadata are wrong"));
        }
        open.pop().unwrap_or_default()
    }

    /// What is inside the group called `name`.
    fn children_of(&self, name: &str) -> impl Iterator<Item = &Self> {
        self.children.iter().filter(move |c| c.name == name).flat_map(|c| &c.children)
    }

    fn value(&self, key: &str) -> Option<&str> {
        self.values.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// A value without its quotes; empty when there is none.
    fn text(&self, key: &str) -> String {
        self.value(key).unwrap_or_default().trim_matches('"').to_owned()
    }

    fn dimensions(&self) -> Vec<Dimension> {
        let dimension =
            |d: &Self| Dimension { name: d.text("DimensionName"), size: d.value("Size").and_then(|s| s.parse().ok()).filter(|&n| n > 0) };
        self.children_of("Dimension").map(dimension).collect()
    }

    fn fields(&self, group: &str, key: &str) -> Vec<Field> {
        let field = |f: &Self| Field {
            name: f.text(key),
            datatype: f.text("DataType"),
            dimensions: f.value("DimList").map(list).unwrap_or_default().into_iter().map(str::to_owned).collect(),
        };
        self.children_of(group).map(field).collect()
    }
}

/// The parts of a list such as `("YDim","XDim")`, or of one value.
fn list(value: &str) -> Vec<&str> {
    let inside = value.strip_prefix('(').and_then(|v| v.strip_suffix(')')).unwrap_or(value);
    inside.split(',').map(|part| part.trim().trim_matches('"')).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projection(code: i32, sphere: i32, parameters: &[f64]) -> Projection {
        let mut all = [0.0; 13];
        all.iter_mut().zip(parameters).for_each(|(to, from)| *to = *from);
        Projection { code, zone: None, sphere, parameters: all }
    }

    #[test]
    fn packed_angles() {
        assert_eq!(degrees(-180_000_000.0), Some(-180.0));
        assert_eq!(degrees(45_030_036.0), Some(45.51));
        assert_eq!(degrees(-10_030_000.0), Some(-10.5));
        assert_eq!(degrees(45_061_000.0), None);
        assert_eq!(degrees(f64::NAN), None);
    }

    #[test]
    fn projections_as_proj_strings() {
        let proj = |code, sphere, parameters: &[f64]| projection(code, sphere, parameters).proj();
        assert_eq!(proj(16, 0, &[6_371_007.181]).unwrap(), "+proj=sinu +lon_0=0 +R=6371007.181 +units=m +no_defs");
        assert_eq!(proj(0, 12, &[]).unwrap(), "+proj=longlat +datum=WGS84 +no_defs");
        let polar = proj(6, 0, &[6_378_273.0, -0.006_694, 0.0, 0.0, -45e6, 70e6]).unwrap();
        assert!(polar.starts_with("+proj=stere +lat_0=90 +lat_ts=70 +lon_0=-45 +a=6378273 +b=63568"), "{polar}");
        let mut utm = projection(1, 0, &[]);
        assert_eq!(utm.proj(), None);
        utm.zone = Some(-13);
        assert_eq!(utm.proj().unwrap(), "+proj=utm +zone=13 +south +a=6378206.4 +b=6356583.8 +units=m +no_defs");
        assert_eq!(
            proj(4, 0, &[0.0, 0.0, 25e6, 25e6, -95e6, 25e6, 1e3]).unwrap().split(" +a").next().unwrap(),
            "+proj=lcc +lat_1=25 +lat_2=25 +lat_0=25 +lon_0=-95 +x_0=1000"
        );
        // Not an angle, no ellipsoid, and no equal in PROJ.
        assert_eq!((proj(16, 0, &[1.0, 0.0, 0.0, 0.0, 99e6 + 99e3]), proj(0, 77, &[]), proj(22, 0, &[])), (None, None, None));
    }

    #[test]
    fn damaged_text_is_left_out_with_a_note() {
        let deep = "GROUP=a\n".repeat(100_000);
        assert!(!Eos::parse(&deep).notes.is_empty());
        let grid = |lines: &str| {
            Eos::parse(&format!(
                "GROUP=GridStructure\nGROUP=GRID_1\nGridName=\"g\"\n{lines}\nEND_GROUP=GRID_1\nEND_GROUP=GridStructure\nEND\n"
            ))
        };
        let good = "XDim=4\nYDim=2\nProjection=GCTP_GEO\nUpperLeftPointMtrs=(-180.0,\n90.0)\nLowerRightMtrs=(180.0,-90.0)";
        let eos = grid(good);
        assert_eq!(eos.grids[0].geo_transform(), [-180.0, 90.0, 0.0, 90.0, 0.0, -90.0]);
        assert_eq!(eos.notes, ["the corners of the grid \"g\" are taken for plain degrees"]);
        for (from, to) in [("XDim=4", "XDim=0"), ("GCTP_GEO", "GCTP_MARS"), ("90.0)\n", "nan)\n"), ("Projection=", "P=")] {
            let eos = grid(&good.replacen(from, to, 1));
            assert!(eos.grids.is_empty() && eos.notes.len() == 1, "{from}: {eos:?}");
        }
        let low = grid(&format!("{good}\nGridOrigin=HDFE_GD_LL"));
        assert_eq!(low.grids[0].geo_transform(), [-180.0, 90.0, 0.0, -90.0, 0.0, 90.0]);
        assert!(low.notes.len() == 2 && low.notes[1].contains("may be mirrored: its first value is taken to be at the lower left"));
        assert_eq!(grid(&format!("{good}\nGridOrigin=HDFE_GD_UL")).notes, eos.notes);
        let whole = grid("XDim=4\nYDim=2\nProjection=GCTP_GEO\nUpperLeftPointMtrs=DEFAULT\nLowerRightMtrs=DEFAULT");
        assert_eq!((whole.grids[0].geo_transform()[0], whole.notes.len()), (-180.0, 0));
    }
}
