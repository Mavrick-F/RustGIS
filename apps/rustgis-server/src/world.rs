//! What is served: a copy of each layer as it was after the last edit, which readers share
//! while the writer ([`crate::writer`]) makes the next. A layer's copy shares its storage with
//! the session's (see `rustgis_data::Features`), so one costs what an edit changed.

use std::sync::Arc;

use rustgis_data::esrijson::EsriType;
use rustgis_data::esripbf_write::OutValue;
use rustgis_data::loss::LossCode;
use rustgis_data::raster::{Crs, Reprojection};
use rustgis_data::{Dataset, Field, FieldType, Geometry, GeometryType, Value, ValueRef, query};
use rustgis_geom::Extent;
use rustgis_map::Layer;
use rustgis_map::design::{Domain, DomainKind, FeatureTemplate};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

/// The columns the server adds to each layer it serves, by their place in its fields.
#[derive(Clone, Copy, Debug)]
pub struct Own {
    pub oid: usize,
    pub gid: usize,
    pub created: usize,
    pub creator: usize,
    pub edited: usize,
    pub editor: usize,
}

const OWN: [(&str, FieldType); 6] = [
    ("OBJECTID", FieldType::Integer),
    ("GlobalID", FieldType::Text),
    ("CreationDate", FieldType::DateTime),
    ("Creator", FieldType::Text),
    ("EditDate", FieldType::DateTime),
    ("Editor", FieldType::Text),
];

/// What serving loses of a layer, said when the server starts, in the layer's description and
/// with each answer it touches.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub code: LossCode,
    pub text: String,
}

/// One layer as it is served.
#[derive(Clone)]
pub struct Served {
    /// Its number in the service.
    pub at: usize,
    /// Its id in the project.
    pub layer: u32,
    pub name: String,
    /// Its name in OGC API addresses.
    pub slug: String,
    pub data: Dataset,
    pub own: Own,
    pub types: Vec<EsriType>,
    /// The longest text each field takes, as clients were told.
    pub lengths: Arc<Vec<usize>>,
    pub templates: Vec<FeatureTemplate>,
    pub domains: Vec<Domain>,
    /// Its features have several points each, or some do.
    pub multipoint: bool,
    /// The features a definition query leaves in.
    pub filter: Option<query::Expr>,
    /// The box around each row's geometry, in the layer's coordinates; empty without one.
    pub boxes: Arc<Vec<Extent>>,
    pub extent: Extent,
    pub to_lonlat: Reprojection,
    pub drawing: Json,
    pub visible: bool,
    pub losses: Vec<Said>,
    /// When it was last edited, in milliseconds since 1970; 0 for never.
    pub edited_at: i64,
}

/// Everything served, after one edit and before the next.
#[derive(Clone)]
pub struct World {
    pub title: String,
    pub layers: Vec<Arc<Served>>,
    /// Goes up with each edit.
    pub generation: i64,
}

impl World {
    pub fn layer(&self, at: usize) -> Option<&Arc<Served>> {
        self.layers.get(at)
    }
}

/// A global id for a row of the project: always the same for the same project, layer and row, so
/// none needs keeping until the row is edited.
fn first_global_id(seed: &str, layer: u32, oid: i64) -> String {
    let hash = Sha256::new().chain_update(seed).chain_update(layer.to_le_bytes()).chain_update(oid.to_le_bytes()).finalize();
    global_id(hash.first_chunk::<16>().copied().unwrap_or_default(), 8)
}

/// 16 bytes as a global id of a UUID `version`, in braces and capitals as Esri writes them.
pub fn global_id(mut b: [u8; 16], version: u8) -> String {
    if let Some(v) = b.get_mut(6) {
        *v = (*v & 0x0f) | (version << 4);
    }
    if let Some(v) = b.get_mut(8) {
        *v = (*v & 0x3f) | 0x80;
    }
    let hex: String = b.iter().map(|b| format!("{b:02X}")).collect();
    let part = |r: std::ops::Range<usize>| hex.get(r).unwrap_or_default().to_string();
    format!("{{{}-{}-{}-{}-{}}}", part(0..8), part(8..12), part(12..16), part(16..20), part(20..32))
}

/// A global id as a client may write it (any case, with or without braces), as it is kept.
pub fn read_global_id(text: &str) -> Option<String> {
    let bare = text.trim().trim_start_matches('{').trim_end_matches('}').to_ascii_uppercase();
    let right =
        bare.len() == 36 && bare.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() });
    right.then(|| format!("{{{bare}}}"))
}

/// What tells a layer from another project's, or from itself after its source changed: its
/// fields, how many rows it has, and every thousandth of them.
pub fn fingerprint(ds: &Dataset) -> String {
    let mut hash = Sha256::new();
    for f in &ds.fields {
        hash.update(format!("{}\u{1}{}\u{2}", f.name, f.ty.label()));
    }
    let rows = ds.features.len();
    hash.update(rows.to_le_bytes());
    for row in (0..rows).step_by(rows / 1000 + 1).filter_map(|r| ds.features.row(r)) {
        if let Some(g) = row.geometry() {
            g.for_each_coord(|c| hash.update([c.x.to_le_bytes(), c.y.to_le_bytes()].concat()));
        }
        row.values().for_each(|v| hash.update(format!("{v}\u{1}")));
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Why a layer can't be served, if it can't.
pub fn refused(l: &Layer) -> Option<&'static str> {
    if l.graphics {
        Some("it is a graphics layer, whose features each have a style of their own")
    } else if l.dataset.windowed {
        Some("it is read in place from its source: load all of it in RustGIS first (layer.loadAll) and save the project")
    } else if l.dataset.coord_crs() == Crs::Engineering {
        Some("it is in a local engineering system, which has no place on the globe")
    } else if l.dataset.lonlat_conversion().is_err() {
        Some("its coordinate system can't be converted to longitude/latitude")
    } else {
        None
    }
}

/// Adds the server's own columns to a layer of the project: rows are numbered from 1.
pub fn add_own_fields(ds: &mut Dataset, seed: &str, layer: u32) -> Result<Own, String> {
    let rows = ds.features.len();
    // A row may be short of values its fields have.
    ds.features.fit_values(ds.fields.len());
    let mut places = [0usize; 6];
    for (place, (at, (name, ty))) in places.iter_mut().zip(OWN.iter().enumerate()) {
        let taken = |n: &str| ds.fields.iter().any(|f| f.name.eq_ignore_ascii_case(n));
        let name = std::iter::once(name.to_string())
            .chain((1..).map(|n| format!("{name}_{n}")))
            .find(|n| !taken(n))
            .ok_or("no free field name")?;
        let value = |row: usize| {
            let oid = i64::try_from(row).unwrap_or(i64::MAX - 1) + 1;
            match at {
                0 => Value::Int(oid),
                1 => Value::Text(first_global_id(seed, layer, oid)),
                _ => Value::Null,
            }
        };
        *place = ds.fields.len();
        ds.features.push_column((0..rows).map(value).collect()).map_err(|_| "the layer's rows changed while it was opened")?;
        ds.fields.push(Field::new(name, *ty));
    }
    let [oid, gid, created, creator, edited, editor] = places;
    Ok(Own { oid, gid, created, creator, edited, editor })
}

impl Served {
    /// A layer of the session as it is served, `before` being how it was served last.
    pub fn of(at: usize, l: &Layer, own: Own, edited_at: i64, before: Option<&Served>) -> Result<Served, String> {
        let data = l.dataset.clone();
        let same_shapes = before.filter(|b| b.data.features.geometry_key().ptr_eq(&data.features.geometry_key()));
        let boxes = match same_shapes {
            Some(b) => b.boxes.clone(),
            None => Arc::new(data.features.rows().map(|r| r.geometry().map(Geometry::extent).unwrap_or_default()).collect::<Vec<_>>()),
        };
        let extent = boxes.iter().filter(|b| !b.is_empty()).fold(Extent::default(), |all, b| all.union(b));
        let multipoint = match same_shapes {
            Some(b) => b.multipoint,
            None => {
                data.geometry_type == GeometryType::Point
                    && data.features.rows().any(|r| matches!(r.geometry(), Some(Geometry::MultiPoint(_))))
            }
        };
        let types = data.fields.iter().enumerate().map(|(i, f)| esri_type(&data, &own, i, f.ty, before)).collect();
        let lengths = match before {
            Some(b) => b.lengths.clone(),
            None => Arc::new((0..data.fields.len()).map(|f| longest(&data, f)).collect()),
        };
        let filter = match l.definition_query.as_deref().filter(|q| !q.trim().is_empty()) {
            Some(q) => Some(query::parse(q, &data).map_err(|e| format!("its definition query can't be read ({e})"))?),
            None => None,
        };
        let mut losses = match before {
            Some(b) => b.losses.clone(),
            None => losses_of(&data, own.oid),
        };
        let drawing = match before {
            Some(b) => b.drawing.clone(),
            None => {
                let (drawing, lost) = crate::drawing::info(l);
                losses.extend(lost);
                drawing
            }
        };
        let to_lonlat = data.lonlat_conversion()?;
        let (domains, templates) = (l.design.domains.clone(), l.design.templates.clone());
        let (name, visible, slug) = (l.name.clone(), l.visible, before.map(|b| b.slug.clone()).unwrap_or_default());
        Ok(Served {
            at,
            layer: l.id,
            name,
            slug,
            data,
            own,
            types,
            lengths,
            templates,
            domains,
            multipoint,
            filter,
            boxes,
            extent,
            to_lonlat,
            drawing,
            visible,
            losses,
            edited_at,
        })
    }

    pub fn crs(&self) -> Crs {
        self.data.coord_crs()
    }

    pub fn len(&self) -> usize {
        self.data.features.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn oid(&self, row: usize) -> i64 {
        match self.data.features.value(row, self.own.oid) {
            ValueRef::Int(n) => n,
            _ => 0,
        }
    }

    pub fn gid(&self, row: usize) -> &str {
        match self.data.features.value(row, self.own.gid) {
            ValueRef::Text(t) => t,
            _ => "",
        }
    }

    /// The row with an object id: rows are in the order of theirs, since each new one is last.
    pub fn row_of(&self, oid: i64) -> Option<usize> {
        row_of(&self.data, self.own.oid, oid)
    }

    /// The row with a global id, looking at each.
    pub fn row_of_gid(&self, gid: &str) -> Option<usize> {
        self.data.features.column(self.own.gid).position(|v| matches!(v, ValueRef::Text(t) if t == gid))
    }

    pub fn is_own(&self, field: usize) -> bool {
        field >= self.own.oid
    }

    pub fn field_name(&self, field: usize) -> &str {
        self.data.fields.get(field).map_or("", |f| f.name.as_str())
    }

    /// A value as Esri's clients read it: dates in milliseconds, yes and no as 1 and 0.
    pub fn out(&self, row: usize, field: usize) -> OutValue {
        out_value(self.data.features.value(row, field))
    }

    /// The layer's description as a coded list or a range, as Esri writes one.
    pub fn domain(&self, field: usize) -> Json {
        let Some(f) = self.data.fields.get(field) else { return Json::Null };
        if f.ty == FieldType::Boolean {
            let codes = json!([{"name": "No", "code": 0}, {"name": "Yes", "code": 1}]);
            return json!({"type": "codedValue", "name": "YesNo", "codedValues": codes, "mergePolicy": "esriMPTDefaultValue", "splitPolicy": "esriSPTDefaultValue"});
        }
        let Some(d) = self.domains.iter().find(|d| d.field.eq_ignore_ascii_case(&f.name)) else { return Json::Null };
        match &d.kind {
            DomainKind::Coded(codes) => {
                let codes: Vec<Json> =
                    codes.iter().map(|(v, name)| json!({"name": name, "code": out_json(&out_value(v.view()))})).collect();
                json!({"type": "codedValue", "name": d.field, "codedValues": codes, "mergePolicy": "esriMPTDefaultValue", "splitPolicy": "esriSPTDefaultValue"})
            }
            DomainKind::Range { min, max } => json!({"type": "range", "name": d.field, "range": [min, max]}),
        }
    }
}

/// See [`Served::row_of`].
pub fn row_of(ds: &Dataset, field: usize, oid: i64) -> Option<usize> {
    let id = |row: usize| if let ValueRef::Int(n) = ds.features.value(row, field) { n } else { i64::MAX };
    let (mut low, mut high) = (0, ds.features.len());
    while low < high {
        let middle = low + (high - low) / 2;
        match id(middle).cmp(&oid) {
            std::cmp::Ordering::Equal => return Some(middle),
            std::cmp::Ordering::Less => low = middle + 1,
            std::cmp::Ordering::Greater => high = middle,
        }
    }
    None
}

pub fn out_value(v: ValueRef<'_>) -> OutValue {
    match v {
        ValueRef::Null => OutValue::Null,
        ValueRef::Int(n) => OutValue::Int(n),
        // JSON has no word for them, and Esri's fields don't hold them.
        ValueRef::Float(n) if !n.is_finite() => OutValue::Null,
        ValueRef::Float(n) => OutValue::Double(n),
        ValueRef::Text(t) => OutValue::Text(t.to_string()),
        ValueRef::Bool(b) => OutValue::Int(i64::from(b)),
        ValueRef::Date(d) => OutValue::Int(d.sort_key().div_euclid(1000)),
        ValueRef::DateTime(t) => OutValue::Int(t.sort_key().div_euclid(1000)),
    }
}

pub fn out_json(v: &OutValue) -> Json {
    match v {
        OutValue::Null => Json::Null,
        OutValue::Int(n) => json!(n),
        OutValue::Double(n) => json!(n),
        OutValue::Text(t) => json!(t),
    }
}

/// A field's type to Esri's clients. Their whole numbers have 32 bits: a field with a larger one
/// is given as decimals, which hold them up to 2^53.
fn esri_type(ds: &Dataset, own: &Own, field: usize, ty: FieldType, before: Option<&Served>) -> EsriType {
    if field == own.oid {
        return EsriType::Oid;
    }
    if field == own.gid {
        return EsriType::GlobalId;
    }
    if let Some(known) = before.and_then(|b| b.types.get(field)) {
        // What clients were told holds while the server runs: an edit past it is refused.
        return *known;
    }
    match ty {
        FieldType::Integer => {
            let small = ds.features.column(field).all(|v| if let ValueRef::Int(n) = v { i32::try_from(n).is_ok() } else { true });
            if small { EsriType::Integer } else { EsriType::Double }
        }
        FieldType::Double => EsriType::Double,
        FieldType::Text => EsriType::String,
        FieldType::Boolean => EsriType::SmallInteger,
        FieldType::Date | FieldType::DateTime => EsriType::Date,
    }
}

/// The longest text a field may take: 255 characters, as Esri's own have, or as many as its longest
/// value already has.
fn longest(ds: &Dataset, field: usize) -> usize {
    ds.features.column(field).map(|v| if let ValueRef::Text(t) = v { t.chars().count() } else { 0 }).fold(255, usize::max)
}

/// What the protocols can't carry of a layer's own data, counted.
fn losses_of(ds: &Dataset, own_from: usize) -> Vec<Said> {
    let mut out = Vec::new();
    let with_zm = ds.features.rows().filter(|r| r.zm().is_some()).count();
    if with_zm > 0 {
        out.push(Said {
            code: LossCode::DroppedZm,
            text: format!("{with_zm} features have heights or measures, which this server doesn't send (they stay in the project)"),
        });
    }
    let (mut unsafe_whole, mut not_finite, mut finer) = (0usize, 0usize, 0usize);
    for field in 0..own_from {
        for v in ds.features.column(field) {
            match v {
                ValueRef::Int(n) if n.unsigned_abs() > 1 << 53 => unsafe_whole += 1,
                ValueRef::Float(n) if !n.is_finite() => not_finite += 1,
                ValueRef::DateTime(t) if t.sort_key().rem_euclid(1000) != 0 => finer += 1,
                _ => {}
            }
        }
    }
    let mut say = |n: usize, code, text: &str| {
        if n > 0 {
            out.push(Said { code, text: format!("{n} {text}") });
        }
    };
    say(unsafe_whole, LossCode::ChangedRounded, "whole numbers are past 2^53 and are sent to Esri clients rounded");
    say(not_finite, LossCode::DroppedValue, "numbers that aren't finite are sent as null");
    say(finer, LossCode::ChangedRounded, "times are finer than a millisecond and are sent to Esri clients cut to one");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_ids_are_read_however_they_are_written() {
        let id = first_global_id("seed", 3, 7);
        assert_eq!(id.len(), 38);
        assert_eq!(first_global_id("seed", 3, 7), id);
        assert_ne!(first_global_id("seed", 3, 8), id);
        assert_eq!(read_global_id(&id.to_lowercase()), Some(id.clone()));
        assert_eq!(read_global_id(id.trim_matches(['{', '}'])), Some(id));
        for bad in ["", "{}", "x", "12345678-1234-1234-1234-1234567890zz", "é2345678-1234-1234-1234-123456789012"] {
            assert_eq!(read_global_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_layer_with_fields_of_the_servers_names_keeps_them() {
        let mut ds = Dataset::new("t", GeometryType::None, vec![Field::new("objectid", FieldType::Text)]);
        ds.push(None, vec![Value::Text("mine".into())]);
        ds.push(None, vec![Value::Text("too".into())]);
        let own = add_own_fields(&mut ds, "s", 1).unwrap();
        assert_eq!(ds.fields[own.oid].name, "OBJECTID_1");
        assert_eq!(ds.features.value(1, 0), ValueRef::Text("too"));
        assert_eq!((row_of(&ds, own.oid, 2), row_of(&ds, own.oid, 3)), (Some(1), None));
    }
}
