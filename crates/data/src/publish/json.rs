//! GeoJSON publishing: prove that the source survives a read/write before replacing it.

use super::{Published, refuse_link, refused, source_lock};
use crate::sync::{FileSync, Synced};
use crate::{DataError, Dataset, Result};
use serde_json::value::RawValue;
use serde_json::{Value as Json, json};
use std::cell::Cell;
use std::path::Path;

/// Why a pass over the document stopped: its run was cancelled, kept apart so that it is reported
/// as a cancellation, or a refusal, in words.
enum Stop {
    Cancelled,
    Refused(String),
}

/// What a pass over the document gives, or why it stopped.
type Passed<T> = std::result::Result<T, Stop>;

impl Stop {
    /// As [`geojson`] reports it: [`DataError::Cancelled`], or the refusal of `path`.
    fn at(self, path: &Path) -> DataError {
        match self {
            Stop::Cancelled => DataError::Cancelled,
            Stop::Refused(why) => refused(path, why),
        }
    }

    /// Carried out of a serde visitor, which can only carry words: a cancellation is noted in
    /// `cancelled` for [`Stop::of_serde`] to tell it apart.
    fn into_serde<E: serde::de::Error>(self, cancelled: &Cell<bool>) -> E {
        match self {
            Stop::Cancelled => {
                cancelled.set(true);
                E::custom(DataError::Cancelled)
            }
            Stop::Refused(why) => E::custom(why),
        }
    }

    /// A serde error back as a [`Stop`]: the cancellation `cancelled` notes, else its words.
    fn of_serde(e: serde_json::Error, cancelled: &Cell<bool>) -> Stop {
        if cancelled.get() { Stop::Cancelled } else { Stop::Refused(e.to_string()) }
    }
}

impl From<DataError> for Stop {
    fn from(e: DataError) -> Stop {
        match e {
            DataError::Cancelled => Stop::Cancelled,
            e => Stop::Refused(e.to_string()),
        }
    }
}

impl From<String> for Stop {
    fn from(why: String) -> Stop {
        Stop::Refused(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Stop {
        Stop::Refused(why.into())
    }
}

impl From<serde_json::Error> for Stop {
    fn from(e: serde_json::Error) -> Stop {
        Stop::Refused(e.to_string())
    }
}

impl From<std::collections::TryReserveError> for Stop {
    fn from(e: std::collections::TryReserveError) -> Stop {
        Stop::Refused(e.to_string())
    }
}

/// Publishes a whole-read GeoJSON layer. Checks source bytes and the original read's digest,
/// then proves that both the original and the edits survive a round trip. Foreign members,
/// duplicate keys and noncanonical number text are refused. A legacy `crs` member is kept, and
/// the layer is written back in the system it declares, which the layer must still be held in. A file
/// with feature ids permits value/geometry edits, but not row changes: the reader doesn't keep
/// those external ids as layer ids.
///
/// A FeatureCollection is never held as one tree of JSON values: each feature is parsed, compared
/// or written and dropped before the next ([`Outline`]), so beside the layer the publish holds
/// the file's text, the text written, the layer as each reads, and one feature at a time. That is
/// less than reading the file whole was planned for ([`crate::io::max_bytes`]), which refuses a
/// larger file before anything is read. Every pass checks Cancel between features; number-text
/// validation, source hashing and reading the stage back check it between blocks. Reading one
/// feature or a collection's other members, a document other than a collection, rendering one
/// feature, hashing prepared bytes or writing/syncing a stage runs to completion before Cancel
/// is seen.
/// The source lock covers every check through the final atomic rename.
pub fn geojson(ds: &Dataset, path: &Path, synced: &Synced) -> Result<Published> {
    let _lock = source_lock(path)?;
    let unchanged = || -> Result<()> {
        refuse_link(path, path)?;
        let changed = synced.files.changed(path)?;
        if changed.is_empty() { Ok(()) } else { Err(refused(path, format!("{} changed since the layer was read", changed.join(", ")))) }
    };
    unchanged()?;
    let bytes = super::read_part(path, crate::io::file_size_error)?.ok_or_else(|| refused(path, "the source file is missing"))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| refused(path, format!("its text isn't UTF-8: {e}")))?;
    // Syntax, nesting and duplicate keys, then number text.
    let original = Outline::of(text).and_then(|original| canonical_numbers(text).map(|()| original));
    // A Cancel after the last check stops as a cancellation, not as what the checks refused.
    crate::progress::check()?;
    let original = original.map_err(|e| e.at(path))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (mut as_read, report) = crate::io::read_geojson(text, &name)?;
    // What the read skipped or said can't be rewritten: refused with what it said, rather than
    // taken for rows the layer added, removed or reordered.
    if report.skipped > 0 || !report.messages.is_empty() {
        let mut said: Vec<&str> = report.messages.texts().collect();
        let skipped = format!("{} features couldn't be read", report.skipped);
        if said.is_empty() {
            said.push(&skipped);
        }
        return Err(refused(path, format!("reading it isn't lossless ({}), so a rewrite wouldn't keep the file", said.join("; "))));
    }
    // Written back in the system the file declares (its legacy `crs` member, else
    // longitude/latitude), so what the kept member says stays true.
    let declared = as_read.coord_crs();
    if ds.coord_crs() != declared {
        // A layer of a project saved before RustGIS kept a file's own coordinates holds them in
        // longitude/latitude.
        return Err(refused(
            path,
            format!(
                "the file's coordinates are in {}, and the layer holds them in {}; add the file again to publish to it, or export a copy",
                declared.label(),
                ds.coord_crs().label()
            ),
        ));
    }
    if ds.crs.unwrap_or(crate::raster::Crs::LonLat) != declared {
        return Err(refused(
            path,
            format!(
                "the file's coordinates are in {}, and the layer's coordinate system was defined as {} since; export a copy instead",
                declared.label(),
                ds.crs.unwrap_or(ds.coord_crs()).label()
            ),
        ));
    }
    as_read.crs = ds.crs;
    if synced.digest_of(&as_read)? != synced.digest()
        && as_read_before_order(&as_read, &original)?.map(|order| synced.digest_of_in(&as_read, &order)).transpose()?
            != Some(synced.digest())
    {
        return Err(refused(path, "it reads otherwise now than when the layer was read; add the file again to compare it"));
    }
    if let Some(at) = original.rebuild_differs(&as_read).map_err(|e| e.at(path))? {
        return Err(refused(
            path,
            format!(
                "reading and rewriting it would change {at}; its geometry, properties, numbers or foreign members aren't fully retained"
            ),
        ));
    }
    // Only the read's field names are needed from here on: the notes name properties left out.
    let as_read_fields = std::mem::take(&mut as_read.fields);
    drop(as_read);
    let written = original.write(ds, text.len()).map_err(|e| e.at(path))?;
    drop(original);
    drop(bytes);
    let output = std::str::from_utf8(&written).map_err(|e| refused(path, e))?;
    let (mut read, _) = crate::io::read_geojson(output, &name)?;
    read.crs = ds.crs;
    let names: std::collections::HashSet<&str> = read.fields.iter().map(|f| f.name.as_str()).collect();
    if ds.fields.len() != names.len() || ds.fields.iter().any(|f| !names.contains(f.name.as_str())) {
        return Err(refused(path, "the edited file wouldn't retain the layer's fields (an empty collection has no schema)"));
    }
    // The text written, rebuilt from what it reads as, is the same document: compared a
    // feature at a time, as the original was.
    if Outline::of(output).and_then(|edited| edited.rebuild_differs(&read)).map_err(|e| e.at(path))?.is_some() {
        return Err(refused(path, "the file couldn't hold the edited layer's geometry and values"));
    }
    let removed: Vec<&str> = as_read_fields.iter().filter(|f| !names.contains(f.name.as_str())).map(|f| f.name.as_str()).collect();
    let notes = if removed.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "{}: {} properties left out after fields were removed or renamed: {}",
            path.display(),
            removed.len(),
            removed.iter().take(5).map(|n| n.chars().take(80).collect::<String>()).collect::<Vec<_>>().join(", ")
        )]
    };
    let (rows, native) = crate::sync::digests(&read)?;
    let targets = vec![(path.to_path_buf(), written)];
    let files = FileSync::of_written(path, &targets)?;
    let staged = crate::io::stage_shapefile(&targets)?;
    let placed = (|| -> Result<()> {
        let (temporary, _) = staged.first().ok_or_else(|| refused(path, "no file was staged"))?;
        if !holds(temporary, targets.first().map(|(_, b)| b.as_slice()).unwrap_or_default())? {
            return Err(refused(path, "the staged file didn't read back as written"));
        }
        unchanged()?;
        crate::progress::check()?;
        crate::io::rename_file(temporary, path)?;
        crate::io::sync_folder(path);
        Ok(())
    })();
    crate::io::unstage(&staged);
    placed?;
    Ok(Published { files, read, rows, native, features: ds.features.len(), notes: notes.into() })
}

/// Whether the file at `path` holds exactly `bytes`, read a block at a time rather than whole,
/// checking Cancel between blocks.
fn holds(path: &Path, bytes: &[u8]) -> Result<bool> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut block = vec![0; 1 << 20];
    let mut rest = bytes;
    loop {
        crate::progress::check()?;
        let n = loop {
            match file.read(&mut block) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                read => break read?,
            }
        };
        let Some(read) = block.get(..n) else { return Ok(false) };
        if n == 0 {
            return Ok(rest.is_empty());
        }
        let Some((expected, after)) = rest.split_at_checked(n) else { return Ok(false) };
        if read != expected {
            return Ok(false);
        }
        rest = after;
    }
}

/// The order a reader before #4196 gave the file's fields in, as indices of `as_read`'s: each
/// feature's keys sorted, as a parsed [`Json`] object holds them, in the order features first gave
/// them. A layer read then has its sync record in that order. Keys are matched by exact name (two
/// fields may differ only in case). `None` when it is the order the file is read in now. Checks
/// Cancel between features.
fn as_read_before_order(as_read: &Dataset, original: &Outline) -> Result<Option<Vec<usize>>> {
    let mut seen = std::collections::HashSet::new();
    let mut order = Vec::with_capacity(as_read.fields.len());
    let mut keys = |feature: &Json| -> Option<()> {
        for key in feature.get("properties").and_then(Json::as_object).into_iter().flat_map(|p| p.keys()) {
            if !seen.contains(key.as_str()) {
                seen.insert(key.clone());
                order.push(as_read.fields.iter().position(|f| f.name == *key)?);
            }
        }
        Some(())
    };
    match original {
        Outline::Collection { features: Some(features), .. } => {
            for raw in features {
                crate::progress::check()?;
                if serde_json::from_str(raw.get()).ok().and_then(|feature| keys(&feature)).is_none() {
                    return Ok(None);
                }
            }
        }
        Outline::Whole(doc) if doc.get("type").and_then(Json::as_str) == Some("Feature") => {
            if keys(doc).is_none() {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }
    let moved = order.len() == as_read.fields.len() && order.iter().enumerate().any(|(i, &at)| i != at);
    Ok(moved.then_some(order))
}

/// A document [`document`] made, written with each feature's properties in the layer's fields'
/// order, where a [`Json`] object holds them sorted (#4196): read back, the layer keeps its
/// order. Every other member is written as the document holds it.
struct InFieldOrder<'a> {
    doc: &'a Json,
    fields: &'a [crate::Field],
}

impl serde::Serialize for InFieldOrder<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let Some(object) = self.doc.as_object() else { return self.doc.serialize(s) };
        let feature = object.get("type").and_then(Json::as_str) == Some("Feature");
        let mut map = s.serialize_map(Some(object.len()))?;
        for (key, value) in object {
            match value {
                Json::Array(features) if !feature && key == "features" => {
                    map.serialize_entry(key, &EachInFieldOrder { features, fields: self.fields })?
                }
                Json::Object(properties) if feature && key == "properties" => {
                    map.serialize_entry(key, &PropertiesInFieldOrder { properties, fields: self.fields })?
                }
                _ => map.serialize_entry(key, value)?,
            }
        }
        map.end()
    }
}

/// A collection's features, each [`InFieldOrder`].
struct EachInFieldOrder<'a> {
    features: &'a [Json],
    fields: &'a [crate::Field],
}

impl serde::Serialize for EachInFieldOrder<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_seq(self.features.iter().map(|doc| InFieldOrder { doc, fields: self.fields }))
    }
}

/// A feature's properties, those the fields name in their order, then any other. The fields'
/// names are unique, as a GeoJSON read gives them and a layer published back to its own file keeps
/// them. Publishing back refuses a schema it can't retain instead of renaming repeated properties
/// as a GeoJSON export does.
struct PropertiesInFieldOrder<'a> {
    properties: &'a serde_json::Map<String, Json>,
    fields: &'a [crate::Field],
}

impl serde::Serialize for PropertiesInFieldOrder<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(self.properties.len()))?;
        let mut named = 0;
        for field in self.fields {
            if let Some(value) = self.properties.get(&field.name) {
                map.serialize_entry(&field.name, value)?;
                named += 1;
            }
        }
        if named < self.properties.len() {
            for (key, value) in self.properties.iter().filter(|(key, _)| !self.fields.iter().any(|f| f.name == **key)) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

/// Builds only the members RustGIS understands, in place of `original`, a document other than a
/// FeatureCollection: a single Feature or a bare geometry. Comparing the original with its
/// rebuild catches anything the reader lost. Keeps a feature's external id; ids require the
/// original one-based row order, since the reader assigns layer ids independently.
fn document(ds: &Dataset, original: &Json) -> Passed<Json> {
    let kind = original.get("type").and_then(Json::as_str).ok_or("its type is missing")?;
    let originals: Vec<&Json> = match kind {
        // [`Outline::of`] never makes a collection [`Outline::Whole`]; refused rather than taken
        // for a bare geometry should one come here.
        "FeatureCollection" => return Err("a collection is published a feature at a time".into()),
        "Feature" => vec![original],
        _ => Vec::new(),
    };
    let mut rows = Rows::new(ds, originals.len(), &Frame::of(&originals))?;
    crate::progress::begin(ds.features.len());
    let mut features = Vec::with_capacity(ds.features.len());
    for (i, f) in ds.features.rows().enumerate() {
        crate::progress::step(1)?;
        features.push(rows.feature(f, originals.get(i).copied())?);
    }
    let mut out = match kind {
        "Feature" if features.len() == 1 => features.pop().ok_or("the feature is missing")?,
        "Feature" => return Err("a single Feature can't hold added or removed rows; export a collection instead".into()),
        _ if ds.fields.is_empty() && features.len() == 1 => {
            let mut geometry = features.first().and_then(|f| f.get("geometry")).cloned().ok_or("the geometry is missing")?;
            // A Feature's numbers were kept as its row was built; a bare geometry had no template.
            keep_numbers(&mut geometry, original)?;
            geometry
        }
        _ => return Err("a bare geometry can't hold attributes or a different number of rows; export a collection instead".into()),
    };
    // A legacy `crs` member says the system the coordinates are in, which they're written in.
    if let (Some(crs), Some(object)) = (original.get("crs"), out.as_object_mut())
        && kind == "Feature"
    {
        object.insert("crs".into(), crs.clone());
    }
    Ok(out)
}

/// How deep a document's containers may nest, counted from its top: serde_json's own limit
/// when it parses a document whole.
const DEPTH_LIMIT: usize = 128;

/// A GeoJSON document as a publish reads it. A FeatureCollection is held as its other members and
/// each feature's text, parsed when a pass needs it and dropped before the next, so no more than
/// one feature is held as [`Json`] values at a time: a tree of them takes many times the text (a
/// 339 MB file took 11 GB). Any other document is one feature and is parsed whole, in one step.
enum Outline<'a> {
    Collection {
        /// The members but `features`.
        root: Json,
        /// Each feature's text; `None` when `features` is missing or isn't an array.
        features: Option<Vec<&'a RawValue>>,
        frame: Frame,
    },
    Whole(Json),
}

/// What [`document`] needs to know of the original's features as a whole.
#[derive(Default)]
struct Frame {
    has_ids: bool,
    /// Which of absent, null and other `properties` the features have.
    shapes: [bool; 3],
    feature_boxes: bool,
}

impl Frame {
    /// Takes in one feature: an object's members, `null` properties or not.
    fn add(&mut self, id: bool, properties: Option<bool>, bbox: bool) {
        self.has_ids |= id;
        self.feature_boxes |= bbox;
        let shape = match properties {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        };
        if let Some(seen) = self.shapes.get_mut(shape) {
            *seen = true;
        }
    }

    /// Features whose `properties` differ in kind: absent, null or present.
    fn mixed(&self) -> bool {
        self.shapes.iter().filter(|&&seen| seen).count() > 1
    }

    /// The frame of a single Feature document, or of none (a bare geometry).
    fn of(originals: &[&Json]) -> Frame {
        let mut frame = Frame::default();
        for f in originals {
            frame.add(f.get("id").is_some(), f.get("properties").map(Json::is_null), f.get("bbox").is_some());
        }
        frame
    }
}

impl<'a> Outline<'a> {
    /// Reads `text`'s outline: its syntax checked, its nesting bounded by [`DEPTH_LIMIT`] and its
    /// keys unique at every depth, without parsing a collection's features into values.
    /// Reading a member, or a feature, is one step: serde_json skips a value without recursing, so
    /// nesting deeper than the limit is refused after it is read, not by overflowing the stack.
    fn of(text: &'a str) -> Passed<Outline<'a>> {
        let collection = text.trim_start().starts_with('{').then(|| members(text)).transpose()?.filter(|(members, _)| {
            members
                .iter()
                .any(|(key, raw)| key == "type" && serde_json::from_str::<String>(raw.get()).is_ok_and(|t| t == "FeatureCollection"))
        });
        let Some((members, features)) = collection else {
            unique_keys(text, 0)?;
            return Ok(Outline::Whole(serde_json::from_str(text)?));
        };
        let mut root = serde_json::Map::new();
        for (key, raw) in members {
            unique_keys(raw.get(), 1)?;
            root.insert(key, serde_json::from_str(raw.get())?);
        }
        let mut frame = Frame::default();
        for feature in features.iter().flatten() {
            crate::progress::check()?;
            unique_keys(feature.get(), 2)?;
            let (id, properties, bbox) = outline_of_feature(feature.get())?;
            frame.add(id, properties, bbox);
        }
        Ok(Outline::Collection { root: Json::Object(root), features, frame })
    }

    /// The first place, as [`difference`] names it, where the document `ds` makes in place of this
    /// one differs from it, `None` when it is the same document.
    fn rebuild_differs(&self, ds: &Dataset) -> Passed<Option<String>> {
        let (root, features, frame) = match self {
            Outline::Whole(doc) => return document(ds, doc).map(|rebuilt| difference(doc, &rebuilt)),
            Outline::Collection { root, features, frame } => (root, features.as_deref().ok_or("its features aren't an array")?, frame),
        };
        let mut rows = Rows::new(ds, features.len(), frame)?;
        let mut found = (ds.features.len() != features.len()).then(|| (vec!["features".to_string()], Some("length changes".to_string())));
        crate::progress::begin(ds.features.len());
        for (i, f) in ds.features.rows().enumerate() {
            crate::progress::step(1)?;
            let template = features.get(i).map(|raw| serde_json::from_str::<Json>(raw.get())).transpose()?;
            let feature = rows.feature(f, template.as_ref())?;
            if found.is_none()
                && let Some(template) = &template
                && let Some((mut at, what)) = differs(template, &feature)
            {
                at.splice(0..0, ["features".to_string(), format!("[{i}]")]);
                found = Some((at, what));
            }
        }
        let rebuilt = rows.root(root)?;
        // As one comparison of the documents would: members before `features` first, then the
        // features, then the rest.
        let other = differs(root, &rebuilt);
        let first = match other {
            Some((at, what)) if at.first().is_some_and(|key| root.get(key).is_some() && key.as_str() < "features") || found.is_none() => {
                Some((at, what))
            }
            _ => found,
        };
        Ok(first.map(described))
    }

    /// The document `ds` makes in place of this one, written with each feature's properties in
    /// the layer's fields' order ([`InFieldOrder`]). A collection is written a feature at a time,
    /// with the members a [`Json`] object would hold, in its order; `size` is the room first
    /// set aside for it, the original's length.
    fn write(&self, ds: &Dataset, size: usize) -> Passed<Vec<u8>> {
        let fields = &ds.fields;
        let (root, features, frame) = match self {
            Outline::Whole(doc) => {
                let edited = document(ds, doc)?;
                return Ok(serde_json::to_vec(&InFieldOrder { doc: &edited, fields })?);
            }
            Outline::Collection { root, features, frame } => (root, features.as_deref().ok_or("its features aren't an array")?, frame),
        };
        let mut rows = Rows::new(ds, features.len(), frame)?;
        let mut out = Vec::new();
        out.try_reserve(size.saturating_add(size / 4))?;
        out.push(b'[');
        crate::progress::begin(ds.features.len());
        for (i, f) in ds.features.rows().enumerate() {
            crate::progress::step(1)?;
            let template = features.get(i).map(|raw| serde_json::from_str::<Json>(raw.get())).transpose()?;
            let feature = rows.feature(f, template.as_ref())?;
            if i > 0 {
                out.push(b',');
            }
            serde_json::to_writer(&mut out, &InFieldOrder { doc: &feature, fields })?;
        }
        out.push(b']');
        // The members in the order a [`Json`] object holds them: `bbox`, `crs`, `features`,
        // `name`, `type`. The collection's box bounds every feature, known once they are written,
        // so the members before `features` go in front of them then: the text moves along once
        // rather than every feature being built again to find the box first.
        let rebuilt = rows.root(root)?;
        let mut head = vec![b'{'];
        for key in ["bbox", "crs"] {
            if let Some(value) = rebuilt.get(key) {
                serde_json::to_writer(&mut head, key)?;
                head.push(b':');
                serde_json::to_writer(&mut head, value)?;
                head.push(b',');
            }
        }
        head.extend_from_slice(b"\"features\":");
        out.splice(0..0, head);
        for key in ["name", "type"] {
            if let Some(value) = rebuilt.get(key) {
                out.push(b',');
                serde_json::to_writer(&mut out, key)?;
                out.push(b':');
                serde_json::to_writer(&mut out, value)?;
            }
        }
        out.push(b'}');
        Ok(out)
    }
}

/// The members of a document's top level and the text of each feature: its members but
/// `features`, each as its text, and the elements of `features`, read one at a time with a Cancel
/// check between them (`None` when `features` is missing or isn't an array). Refuses a key that
/// repeats.
type Members<'a> = (Vec<(String, &'a RawValue)>, Option<Vec<&'a RawValue>>);

/// Reads [`Members`] from `text`.
fn members(text: &str) -> Passed<Members<'_>> {
    /// The top level; `cancelled` is set when Cancel stops the read ([`Stop::into_serde`]).
    struct Top<'c> {
        cancelled: &'c Cell<bool>,
    }
    impl<'de> serde::de::Visitor<'de> for Top<'_> {
        type Value = Members<'de>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
            let mut members: Vec<(String, &'de RawValue)> = Vec::new();
            let mut features = None;
            let mut keys = std::collections::HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                crate::progress::check().map_err(|e| Stop::from(e).into_serde(self.cancelled))?;
                if !keys.insert(key.clone()) {
                    return Err(serde::de::Error::custom(format!("duplicate key '{}'", key.chars().take(80).collect::<String>())));
                }
                if key == "features" {
                    features = map.next_value_seed(Features { cancelled: self.cancelled })?;
                } else {
                    members.push((key, map.next_value()?));
                }
            }
            Ok((members, features))
        }
    }
    /// The elements of `features` when it is an array, checking Cancel between them; anything
    /// else is skipped.
    struct Features<'c> {
        cancelled: &'c Cell<bool>,
    }
    impl<'de> serde::de::DeserializeSeed<'de> for Features<'_> {
        type Value = Option<Vec<&'de RawValue>>;
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<Self::Value, D::Error> {
            d.deserialize_any(self)
        }
    }
    impl<'de> serde::de::Visitor<'de> for Features<'_> {
        type Value = Option<Vec<&'de RawValue>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a JSON value")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error> {
            let mut each = Vec::new();
            while let Some(feature) = seq.next_element()? {
                crate::progress::check().map_err(|e| Stop::from(e).into_serde(self.cancelled))?;
                each.push(feature);
            }
            Ok(Some(each))
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
            while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
    }
    let cancelled = Cell::new(false);
    let mut de = serde_json::Deserializer::from_str(text);
    let members =
        serde::de::Deserializer::deserialize_map(&mut de, Top { cancelled: &cancelled }).map_err(|e| Stop::of_serde(e, &cancelled))?;
    de.end()?;
    Ok(members)
}

/// What [`Frame`] takes from one feature of a collection, from its text checked by
/// [`unique_keys`]: whether it has an `id`, whether its `properties` are null (`None`: absent)
/// and whether it has a `bbox`. Refuses an object whose members can't be read, rather than taking
/// it for one with none of them and skipping the checks that depend on them.
fn outline_of_feature(text: &str) -> Passed<(bool, Option<bool>, bool)> {
    /// A member that is there, `null` included, which an `Option` alone would take for absent.
    fn present<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<&'de RawValue>, D::Error> {
        serde::Deserialize::deserialize(d).map(Some)
    }
    #[derive(serde::Deserialize)]
    struct Members<'a> {
        #[serde(borrow, default, deserialize_with = "present")]
        id: Option<&'a RawValue>,
        #[serde(borrow, default, deserialize_with = "present")]
        properties: Option<&'a RawValue>,
        #[serde(borrow, default, deserialize_with = "present")]
        bbox: Option<&'a RawValue>,
    }
    // Anything but an object has none of them.
    if !text.starts_with('{') {
        return Ok((false, None, false));
    }
    let m = serde_json::from_str::<Members>(text)?;
    Ok((m.id.is_some(), m.properties.map(|p| p.get() == "null"), m.bbox.is_some()))
}

/// Rows written as features in place of a document's original ones, found by position.
struct Rows<'d> {
    ds: &'d Dataset,
    rows_changed: bool,
    feature_boxes: bool,
    /// The box of every feature built so far.
    total: Option<[f64; 4]>,
}

impl<'d> Rows<'d> {
    /// Refuses rows that can't take the place of `count` originals of `frame`: added, removed or
    /// reordered rows where features have ids or mix absent, null and empty properties.
    fn new(ds: &'d Dataset, count: usize, frame: &Frame) -> Passed<Rows<'d>> {
        let rows_changed = ds.features.len() != count || ds.features.rows().enumerate().any(|(i, f)| f.id() != i as u64 + 1);
        if frame.has_ids && rows_changed {
            return Err(
                "it has feature ids; publishing added, removed or reordered rows couldn't preserve their identities; export a copy instead"
                    .into(),
            );
        }
        // Without fields, each row keeps its original's absent, null or object `properties`, found by
        // position; a changed row set would move those onto other rows.
        if ds.fields.is_empty() && frame.mixed() && rows_changed {
            return Err(
                "its features mix absent, null and empty properties; publishing added, removed or reordered rows couldn't keep each one's; export a copy instead"
                    .into(),
            );
        }
        Ok(Rows { ds, rows_changed, feature_boxes: frame.feature_boxes, total: None })
    }

    /// Row `f` as a feature in place of `template`, its original at the same position: its id
    /// and, without fields, its kind of `properties` kept, and its numbers spelled as the
    /// template spells them ([`keep_numbers`]).
    fn feature(&mut self, f: crate::RowRef, template: Option<&Json>) -> Passed<Json> {
        let ds = self.ds;
        let mut properties = serde_json::Map::new();
        if f.values().len() != ds.fields.len() {
            return Err("a row doesn't have one value per field".into());
        }
        for (field, value) in ds.fields.iter().zip(f.values()) {
            if value.is_non_finite() {
                return Err(Stop::Refused(format!("field '{}' has a number JSON can't hold", field.name)));
            }
            if properties.insert(field.name.clone(), value.to_json()).is_some() {
                return Err(Stop::Refused(format!("field name '{}' occurs more than once", field.name)));
            }
        }
        let mut feature =
            json!({"type": "Feature", "properties": properties, "geometry": f.geometry().map(crate::io::geometry_to_geojson)});
        if let Some(id) = template.and_then(|t| t.get("id")) {
            feature["id"] = id.clone();
        }
        // Null and absent properties are distinct from an empty object in the source document.
        if ds.fields.is_empty()
            && let Some(template) = template
            && let Some(object) = feature.as_object_mut()
        {
            match template.get("properties") {
                Some(Json::Null) => {
                    object.insert("properties".into(), Json::Null);
                }
                None => {
                    object.remove("properties");
                }
                _ => {}
            }
        }
        // A bbox describes the coordinates, so it is recomputed from what is written; a source box
        // that doesn't match its own coordinates fails the round trip and is refused.
        let mut own = None;
        if let Some(geometry) = feature.get("geometry") {
            extent(geometry, &mut own);
        }
        if let Some(own) = own {
            grow(&mut self.total, own);
            // A row in its place keeps its own choice; after rows change, any box means boxes for all.
            let boxed = match template {
                Some(template) if !self.rows_changed => template.get("bbox").is_some(),
                _ => self.feature_boxes,
            };
            if boxed {
                feature["bbox"] = json!(own);
            }
        }
        if let Some(template) = template {
            keep_numbers(&mut feature, template)?;
        }
        Ok(feature)
    }

    /// A collection's members but `features`, made in place of the original's `root` once every
    /// row is built: its type, name and legacy `crs` as they were, and its box, if it had one,
    /// around every feature.
    fn root(&self, root: &Json) -> Passed<Json> {
        let mut out = json!({"type": "FeatureCollection"});
        if let Some(name) = root.get("name") {
            out["name"] = name.clone();
        }
        if let Some(original) = root.get("bbox") {
            let total = self.total.ok_or("its bbox can't be kept: no geometry is left to bound; export a copy instead")?;
            let mut bbox = json!(total);
            keep_numbers(&mut bbox, original)?;
            out["bbox"] = bbox;
        }
        // A legacy `crs` member says the system the coordinates are in, which they're written in.
        if let Some(crs) = root.get("crs") {
            out["crs"] = crs.clone();
        }
        Ok(out)
    }
}

/// Widens `acc` (`[west, south, east, north]`) by the positions of a written GeoJSON geometry:
/// its `coordinates`, or the members of a GeometryCollection. A null geometry adds nothing.
/// The geometry was written by RustGIS from a layer whose nesting the reader bounded.
fn extent(geometry: &Json, acc: &mut Option<[f64; 4]>) {
    match geometry {
        Json::Array(items) if items.first().is_some_and(Json::is_number) => {
            if let (Some(x), Some(y)) = (items.first().and_then(Json::as_f64), items.get(1).and_then(Json::as_f64)) {
                grow(acc, [x, y, x, y]);
            }
        }
        Json::Array(items) => items.iter().for_each(|item| extent(item, acc)),
        Json::Object(object) => {
            if let Some(coordinates) = object.get("coordinates") {
                extent(coordinates, acc);
            }
            if let Some(Json::Array(members)) = object.get("geometries") {
                members.iter().for_each(|member| extent(member, acc));
            }
        }
        _ => {}
    }
}

/// Widens `acc` to cover `other`, both `[west, south, east, north]`.
fn grow(acc: &mut Option<[f64; 4]>, [w, s, e, n]: [f64; 4]) {
    let [aw, as_, ae, an] = *acc.get_or_insert([w, s, e, n]);
    *acc = Some([aw.min(w), as_.min(s), ae.max(e), an.max(n)]);
}

/// Keeps the original JSON number type where it says exactly the same decimal value. Geometry
/// coordinates are held as f64, but an untouched source `1` need not become `1.0`. Decimal text
/// is compared as the decimal it says, without rounding through f64, in fixed-point or exponent
/// form alike (`1e16` and `10000000000000000` match).
fn keep_numbers(out: &mut Json, original: &Json) -> Passed<()> {
    crate::progress::check()?;
    match (out, original) {
        (Json::Number(a), Json::Number(b)) => {
            if a == b {
                *a = b.clone();
            } else {
                let (a_text, b_text) = (a.to_string(), b.to_string());
                if super::decimal(a_text.as_bytes()).zip(super::decimal(b_text.as_bytes())).is_some_and(|(a, b)| a == b) {
                    *a = b.clone();
                }
            }
        }
        (Json::Object(out), Json::Object(original)) => {
            for (key, value) in out {
                if let Some(old) = original.get(key) {
                    keep_numbers(value, old)?;
                }
            }
        }
        (Json::Array(out), Json::Array(original)) => {
            for (value, old) in out.iter_mut().zip(original) {
                keep_numbers(value, old)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Names the first member or array position a rebuild would change, without printing its
/// value: a member whose JSON type changes says from what to what, an array whose length changes
/// says so. Parsed JSON is depth-limited by serde; each key in this diagnostic is bounded.
fn difference(a: &Json, b: &Json) -> Option<String> {
    differs(a, b).map(described)
}

/// A place [`differs`] found, as [`difference`] names it.
fn described((path, what): (Vec<String>, Option<String>)) -> String {
    // Keys are compared whole and clipped only here, where they are shown.
    let path = if path.is_empty() {
        "the document".to_string()
    } else {
        path.iter().map(|key| key.chars().take(80).collect::<String>()).collect::<Vec<_>>().join(".")
    };
    match what {
        Some(what) => format!("{path}, whose {what}"),
        None => path,
    }
}

/// [`difference`]: the path to the first change, and what changes there beside the value.
fn differs(a: &Json, b: &Json) -> Option<(Vec<String>, Option<String>)> {
    if a == b {
        return None;
    }
    let kind = |v: &Json| match v {
        Json::Null => "null",
        Json::Bool(_) => "true or false",
        Json::Number(_) => "number",
        Json::String(_) => "text",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    };
    let within = |key: String, rest: Option<(Vec<String>, Option<String>)>| {
        rest.map(|(mut path, what)| {
            path.insert(0, key);
            (path, what)
        })
    };
    match (a, b) {
        (Json::Object(a), Json::Object(b)) => {
            for (key, value) in a {
                let Some(other) = b.get(key) else { return Some((vec![key.clone()], None)) };
                if let Some(found) = within(key.clone(), differs(value, other)) {
                    return Some(found);
                }
            }
            b.keys().find(|k| !a.contains_key(*k)).map(|k| (vec![k.clone()], None))
        }
        (Json::Array(a), Json::Array(b)) if a.len() == b.len() => {
            a.iter().zip(b).enumerate().find_map(|(i, (a, b))| within(format!("[{i}]"), differs(a, b)))
        }
        (Json::Array(_), Json::Array(_)) => Some((Vec::new(), Some("length changes".into()))),
        _ if kind(a) != kind(b) => Some((Vec::new(), Some(format!("type changes ({} to {})", kind(a), kind(b))))),
        _ => Some((Vec::new(), None)),
    }
}

/// Refuses number text that a JSON writer would spell differently (including -0, trailing
/// decimal zeros and noncanonical exponent notation). Quotes and escapes are skipped, so numbers inside a
/// text attribute are untouched. JSON validity is checked separately by the deserializer.
fn canonical_numbers(text: &str) -> Passed<()> {
    let b = text.as_bytes();
    let (mut i, mut quoted, mut checked) = (0usize, false, 0usize);
    while let Some(&c) = b.get(i) {
        if i.saturating_sub(checked) >= 65536 {
            crate::progress::check()?;
            checked = i;
        }
        if quoted {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                quoted = false;
            }
        } else if c == b'"' {
            quoted = true;
        } else if c == b'-' || c.is_ascii_digit() {
            let start = i;
            i += 1;
            while b.get(i).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-')) {
                i += 1;
            }
            let raw = text.get(start..i).ok_or("a number's text isn't valid")?;
            let number: serde_json::Number = serde_json::from_str(raw)?;
            let spelled = number.to_string();
            if spelled != raw {
                let clip = |t: &str| if t.len() > 40 { format!("{}…", t.chars().take(40).collect::<String>()) } else { t.to_string() };
                return Err(Stop::Refused(format!(
                    "a number at byte {} ({}) would be spelled {} by a rewrite",
                    start + 1,
                    clip(raw),
                    clip(&spelled)
                )));
            }
            continue;
        }
        i += 1;
    }
    Ok(())
}

/// Rejects duplicate decoded keys at every depth without allocating a JSON tree, and containers
/// nested deeper than [`DEPTH_LIMIT`] counted from the document's top, `depth` being how many
/// enclose `text`. Recursively borrowed RawValues are already valid JSON, and the depth bound
/// bounds the recursion. Containers check Cancel per member.
fn unique_keys(text: &str, depth: usize) -> Passed<()> {
    /// A container `depth` deep; `cancelled` is set when Cancel stops the read
    /// ([`Stop::into_serde`]).
    struct Keys<'c> {
        depth: usize,
        cancelled: &'c Cell<bool>,
    }
    impl<'de> serde::de::Visitor<'de> for Keys<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a JSON object or array")
        }
        /// Decodes each key once and refuses duplicates before visiting its raw value.
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<(), A::Error> {
            let mut keys = std::collections::HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                crate::progress::check().map_err(|e| Stop::from(e).into_serde(self.cancelled))?;
                if !keys.insert(key.clone()) {
                    return Err(serde::de::Error::custom(format!("duplicate key '{}'", key.chars().take(80).collect::<String>())));
                }
                let raw: &serde_json::value::RawValue = map.next_value()?;
                unique_keys(raw.get(), self.depth + 1).map_err(|e| e.into_serde(self.cancelled))?;
            }
            Ok(())
        }
        /// Borrows each element's JSON so the traversal doesn't allocate another array.
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
            while let Some(raw) = seq.next_element::<&serde_json::value::RawValue>()? {
                crate::progress::check().map_err(|e| Stop::from(e).into_serde(self.cancelled))?;
                unique_keys(raw.get(), self.depth + 1).map_err(|e| e.into_serde(self.cancelled))?;
            }
            Ok(())
        }
    }
    if !matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'[')) {
        return Ok(());
    }
    if depth + 1 >= DEPTH_LIMIT {
        return Err(Stop::Refused(format!("its containers nest deeper than {} levels", DEPTH_LIMIT - 1)));
    }
    let cancelled = Cell::new(false);
    serde::de::Deserializer::deserialize_any(&mut serde_json::Deserializer::from_str(text), Keys { depth, cancelled: &cancelled })
        .map_err(|e| Stop::of_serde(e, &cancelled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Value;

    const SOURCE: &str = r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[1,2]}}]}"#;

    /// A whole-read GeoJSON and the same sync point Add Data takes.
    fn loaded(text: &str) -> (tempfile::TempDir, std::path::PathBuf, Dataset, Synced) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("parcels.geojson");
        std::fs::write(&path, text).unwrap();
        let ds = crate::io::read_path(&path).unwrap().0;
        let sync = Synced::record(FileSync::read(&path).unwrap(), &ds).unwrap();
        (dir, path, ds, sync)
    }

    /// GeoJSON publishing refuses an oversized original with vector recovery advice.
    #[test]
    fn oversized_geojson_publish_gives_vector_advice() {
        use crate::io::{FileSizeAdvice, file_size_error_args, max_bytes};

        let (_dir, path, ds, mut sync) = loaded(SOURCE);
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(max_bytes() + 1).unwrap();
        sync.files = FileSync::read(&path).unwrap();

        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        let limit = (max_bytes() >> 20).to_string();
        assert_eq!(file_size_error_args(&error), Some((path.to_str().unwrap(), limit.as_str(), FileSizeAdvice::Vector)));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), max_bytes() + 1);
    }

    /// A layer is published with its properties in its fields' order, so the file reads back as
    /// the layer is and the layer keeps its order (#4196). A layer whose sync record was taken
    /// before, when the reader sorted each feature's keys, still publishes, in its own order.
    #[test]
    fn a_layer_publishes_in_its_field_order_and_an_older_record_still_matches() {
        let text = r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"a","zeta":1,"Beta":2,"alpha":3,"Name":"b"},"geometry":{"type":"Point","coordinates":[1,2]}}]}"#;
        let names = |ds: &Dataset| ds.fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        let edited = |ds: &Dataset, field: &str| {
            let mut ds = ds.clone();
            let at = ds.field_index(field).unwrap();
            let mut rows: Vec<_> = ds.features.iter().cloned().collect();
            if let Some(v) = rows.first_mut().and_then(|f| f.attrs.get_mut(at)) {
                *v = Value::Int(9);
            }
            ds.features = rows.into();
            ds
        };
        let (_dir, path, ds, sync) = loaded(text);
        assert_eq!(names(&ds), ["name", "zeta", "Beta", "alpha", "Name"]);
        let ds = edited(&ds, "zeta");
        let published = geojson(&ds, &path, &sync).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains(r#""properties":{"name":"a","zeta":9,"Beta":2,"alpha":3,"Name":"b"}"#), "{written}");
        assert_eq!(names(&published.read), names(&ds));
        assert_eq!(published.rows, crate::sync::rows_digest(&ds).unwrap());
        // As a project saved before #4196 holds it: each feature's keys sorted (two of them told
        // apart only by case), and its record so: the layer as the same file written sorted reads.
        let (_dir, path, _, _) = loaded(text);
        let sorted =
            text.replace(r#""name":"a","zeta":1,"Beta":2,"alpha":3,"Name":"b""#, r#""Beta":2,"Name":"b","alpha":3,"name":"a","zeta":1"#);
        let before = crate::io::read_geojson(&sorted, "parcels.geojson").unwrap().0;
        assert_eq!(names(&before), ["Beta", "Name", "alpha", "name", "zeta"]);
        let sync = Synced::record(FileSync::read(&path).unwrap(), &before).unwrap();
        let published = geojson(&edited(&before, "zeta"), &path, &sync).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains(r#""properties":{"Beta":2,"Name":"b","alpha":3,"name":"a","zeta":9}"#), "{written}");
        assert_eq!(names(&published.read), names(&before));
    }

    /// Mutates an attribute through the shared feature container's copy-on-write API.
    fn rename_owner(ds: &mut Dataset, owner: &str) {
        let mut rows: Vec<_> = ds.features.iter().cloned().collect();
        rows.first_mut().unwrap().attrs[0] = Value::Text(owner.into());
        ds.features = rows.into();
    }

    /// A Cancel at any of a publish's checks stops it as a cancellation, not a refusal, and leaves
    /// the file as it was: in each pass over a collection with a box, and over a single Feature.
    #[test]
    fn a_cancel_at_any_check_stops_as_a_cancellation() {
        use crate::progress::tests::Counted;
        let boxed = r#"{"type":"FeatureCollection","bbox":[1,2,3,4],"features":[{"type":"Feature","properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[1,2]}},{"type":"Feature","properties":{"owner":"Lee"},"geometry":{"type":"Point","coordinates":[3,4]}}]}"#;
        let single = r#"{"type":"Feature","properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[1,2]}}"#;
        for text in [boxed, single] {
            let finished = (0..1000).find(|&at| {
                let (_dir, path, mut ds, sync) = loaded(text);
                rename_owner(&mut ds, "Jones");
                let probe = std::sync::Arc::new(Counted { after_checks: Some(at), ..Default::default() });
                let result = {
                    let _installed = crate::progress::install(Some(probe));
                    geojson(&ds, &path, &sync)
                };
                if let Err(e) = &result {
                    assert!(matches!(e, crate::DataError::Cancelled), "cancelled at check {at}: {e}");
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
                }
                result.is_ok()
            });
            assert!(finished.is_some_and(|at| at > 0), "{finished:?}");
        }
    }

    /// A difference in a root member with a long key is named as that member, clipped only where
    /// it's shown, ahead of a feature that differs too.
    #[test]
    fn a_long_root_key_is_named_as_the_difference() {
        let key = "k".repeat(100);
        let root = serde_json::json!({ key.clone(): 1, "type": "FeatureCollection" });
        let rebuilt = serde_json::json!({ "type": "FeatureCollection" });
        let (path, what) = differs(&root, &rebuilt).unwrap();
        assert_eq!(path, std::slice::from_ref(&key));
        assert_eq!(what, None);
        assert_eq!(described((path, what)), "k".repeat(80));
    }

    #[test]
    fn an_attribute_edit_keeps_source_members_and_integer_coordinates() {
        let (_dir, path, mut ds, sync) = loaded(SOURCE);
        rename_owner(&mut ds, "Jones");
        let out = geojson(&ds, &path, &sync).unwrap();
        assert!(out.notes.is_empty());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<Json>(&text).unwrap(), serde_json::from_str::<Json>(&SOURCE.replace("Smith", "Jones")).unwrap());
        assert!(text.contains("[1,2]"));
        assert!(out.files.changed(&path).unwrap().is_empty());
        let sync = Synced { files: out.files, rows: out.rows, native: None };
        rename_owner(&mut ds, "Taylor");
        geojson(&ds, &path, &sync).unwrap();
    }

    /// A link present at load or introduced after the first fingerprint check stays intact.
    #[cfg(unix)]
    #[test]
    fn a_linked_source_is_refused_even_when_introduced_during_preparation() {
        struct Linked {
            path: std::path::PathBuf,
            target: std::path::PathBuf,
            changed: std::sync::atomic::AtomicBool,
        }
        impl Linked {
            /// Replaces the entry with a link to identical bytes, so fingerprint checks alone pass.
            fn link(&self) {
                std::fs::rename(&self.path, &self.target).unwrap();
                std::os::unix::fs::symlink(&self.target, &self.path).unwrap();
            }
        }
        impl crate::progress::Probe for Linked {
            /// Changes the source entry without requesting cancellation.
            fn cancelled(&self) -> bool {
                false
            }
            /// Installs the link when row hashing starts, after the initial file check.
            fn begin(&self, total: u64) {
                if total == 1 && !self.changed.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    self.link();
                }
            }
            /// Progress is irrelevant to this source-change probe.
            fn advance(&self, _: u64) {}
        }
        for during in [false, true] {
            let (dir, path, mut ds, sync) = loaded(SOURCE);
            rename_owner(&mut ds, "Jones");
            let target = dir.path().join("original.geojson");
            let probe = std::sync::Arc::new(Linked { path: path.clone(), target: target.clone(), changed: false.into() });
            if !during {
                probe.link();
            }
            let e = {
                let _installed = crate::progress::install(during.then_some(probe as std::sync::Arc<dyn crate::progress::Probe>));
                geojson(&ds, &path, &sync).err().unwrap().to_string()
            };
            assert!(e.contains("symbolic link") && e.contains("nothing was written"), "{e}");
            assert_eq!(std::fs::read_link(&path).unwrap(), target);
            assert_eq!(std::fs::read_to_string(target).unwrap(), SOURCE);
            assert!(sync.files.changed(&path).unwrap().is_empty());
        }
    }

    /// A file with a legacy `crs` member keeps it, and is written back in its system: an edited
    /// point lands where it was put, in the file's own coordinates.
    #[test]
    fn a_legacy_crs_member_is_kept_and_the_layer_written_back_in_it() {
        let lv95 = r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"urn:ogc:def:crs:EPSG::2056"}},"features":[{"type":"Feature","properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[2600000,1200000]}}]}"#;
        let (_dir, path, mut ds, sync) = loaded(lv95);
        let system = crate::raster::Crs::from_epsg(2056).unwrap();
        assert_eq!(ds.coord_crs(), system);
        rename_owner(&mut ds, "Jones");
        let mut rows: Vec<_> = ds.features.iter().cloned().collect();
        rows.first_mut().unwrap().geometry = Some(crate::Geometry::Point(rustgis_geom::Coord::new(2_600_010.5, 1_200_020.0)));
        ds.features = rows.into();
        let out = geojson(&ds, &path, &sync).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let want = lv95.replace("Smith", "Jones").replace("[2600000,1200000]", "[2600010.5,1200020.0]");
        assert_eq!(serde_json::from_str::<Json>(&text).unwrap(), serde_json::from_str::<Json>(&want).unwrap());
        assert_eq!(out.read.coord_crs(), system);
        // And again from what it wrote.
        let sync = Synced { files: out.files, rows: out.rows, native: out.native };
        rename_owner(&mut ds, "Taylor");
        geojson(&ds, &path, &sync).unwrap();
        // A `crs` of null says nothing and is kept as it is.
        let null = SOURCE.replace("\"features\":[", "\"crs\":null,\"features\":[");
        let (_dir, path, mut ds, sync) = loaded(&null);
        rename_owner(&mut ds, "Jones");
        geojson(&ds, &path, &sync).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"crs\":null"));
        // A layer whose system was defined again isn't written into a file that says the old one.
        let (_dir, path, ds, sync) = loaded(lv95);
        let redefined = crate::io::define_projection(&ds, crate::raster::Crs::from_epsg(21781).unwrap()).unwrap();
        let e = geojson(&redefined, &path, &sync).err().unwrap().to_string();
        assert!(e.contains("EPSG:2056") && e.contains("EPSG:21781") && e.contains("nothing was written"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), lv95);
    }

    #[test]
    fn a_changed_source_is_left_untouched() {
        let (_dir, path, mut ds, sync) = loaded(SOURCE);
        rename_owner(&mut ds, "Jones");
        let changed = SOURCE.replace("Smith", "Someone else");
        std::fs::write(&path, &changed).unwrap();
        assert!(geojson(&ds, &path, &sync).err().unwrap().to_string().contains("changed since"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), changed);
    }

    #[test]
    fn a_lossy_rewrite_is_refused_without_changing_the_file() {
        for text in [
            SOURCE.replace("\"type\":\"FeatureCollection\"", "\"type\":\"FeatureCollection\",\"custom\":42"),
            SOURCE.replace("\"type\":\"Point\"", "\"type\":\"Point\",\"bbox\":[1,2,1,2]"),
            SOURCE.replace("[1,2]", "[1,2,3]"),
            SOURCE.replace("\"features\":[", "\"bbox\":[0,0,9,9],\"features\":["),
            SOURCE.replace("[1,2]", "[1.00,2]"),
            SOURCE.replace("\"owner\":\"Smith\"", "\"owner\":\"Lost\",\"owner\":\"Smith\""),
            SOURCE.replace("\"owner\":\"Smith\"", "\"owner\":{\"name\":\"Smith\"}"),
        ] {
            let (_dir, path, ds, sync) = loaded(&text);
            let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
            assert!(error.contains("nothing was written"), "{error}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    /// The refusals say why: a member whose type a rewrite changes says from what to what, number
    /// text names the writer's spelling, and a file the reader can't read whole says what it said
    /// rather than blaming rows the layer changed.
    #[test]
    fn refusals_give_the_reason() {
        let mixed = r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"age":4},"geometry":{"type":"Point","coordinates":[1,2]}},{"type":"Feature","properties":{"age":"old"},"geometry":{"type":"Point","coordinates":[1,2]}}]}"#;
        let (_dir, path, ds, sync) = loaded(mixed);
        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        assert!(error.contains("would change features.[0].properties.age, whose type changes (number to text);"), "{error}");
        assert!(!error.contains("value or size"), "{error}");

        let small = SOURCE.replace("[1,2]", "[1,0.000004]");
        let (_dir, path, ds, sync) = loaded(&small);
        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        assert!(error.contains("(0.000004) would be spelled 4e-6 by a rewrite"), "{error}");

        let unreadable = SOURCE
            .replace("]}", r#",{"type":"Feature","properties":{"owner":"Gone"},"geometry":{"type":"Point","coordinates":"nowhere"}}]}"#);
        let (_dir, path, ds, sync) = loaded(&unreadable);
        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        assert!(error.contains("reading it isn't lossless") && !error.contains("reordered"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), unreadable);
    }

    #[test]
    fn a_bbox_is_recomputed_from_the_edited_geometry() {
        let text = r#"{"type":"FeatureCollection","bbox":[1,2,5,6],"features":[{"type":"Feature","bbox":[1,2,1,2],"properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[1,2]}},{"type":"Feature","bbox":[3,4,5,6],"properties":{"owner":"Jones"},"geometry":{"type":"LineString","coordinates":[[3,4],[5,6]]}}]}"#;
        let (_dir, path, mut ds, sync) = loaded(text);
        rename_owner(&mut ds, "Taylor");
        geojson(&ds, &path, &sync).unwrap();
        let parsed = |t: &str| serde_json::from_str::<Json>(t).unwrap();
        assert_eq!(parsed(&std::fs::read_to_string(&path).unwrap()), parsed(&text.replace("Smith", "Taylor")));
        let (_dir, path, mut ds, sync) = loaded(text);
        let mut rows: Vec<_> = ds.features.iter().cloned().collect();
        rows.first_mut().unwrap().geometry = Some(crate::Geometry::Point(crate::Coord::new(7.5, 0.0)));
        ds.features = rows.into();
        geojson(&ds, &path, &sync).unwrap();
        let written: Json = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["bbox"], json!([3.0, 0.0, 7.5, 6]));
        assert_eq!(written["features"][0]["bbox"], json!([7.5, 0.0, 7.5, 0.0]));
        assert_eq!(written["features"][1]["bbox"], json!([3, 4, 5, 6]));
        // A row removed shrinks the collection's box; one added gets a box of its own.
        let (_dir, path, mut ds, sync) = loaded(text);
        let mut rows: Vec<_> = ds.features.iter().skip(1).cloned().collect();
        let mut added = rows.first().unwrap().clone();
        added.geometry = Some(crate::Geometry::Point(crate::Coord::new(4.0, 5.0)));
        rows.push(added);
        ds.features = rows.into();
        geojson(&ds, &path, &sync).unwrap();
        let written: Json = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["bbox"], json!([3.0, 4.0, 5, 6]));
        assert_eq!(written["features"][1]["bbox"], json!([4.0, 5.0, 4.0, 5.0]));
    }

    #[test]
    fn a_feature_without_a_bbox_keeps_none_beside_one_that_has_it() {
        let text = r#"{"type":"FeatureCollection","features":[{"type":"Feature","bbox":[1,2,1,2],"properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[1,2]}},{"type":"Feature","properties":{"owner":"Jones"},"geometry":{"type":"Point","coordinates":[3,4]}}]}"#;
        let (_dir, path, mut ds, sync) = loaded(text);
        rename_owner(&mut ds, "Taylor");
        geojson(&ds, &path, &sync).unwrap();
        let written: Json = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["features"][0]["bbox"], json!([1, 2, 1, 2]));
        assert!(written["features"][1].get("bbox").is_none());
    }

    #[test]
    fn a_collection_bbox_with_nothing_left_to_bound_is_refused() {
        let text = r#"{"type":"FeatureCollection","bbox":[1,2,1,2],"features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[1,2]}}]}"#;
        let (_dir, path, mut ds, sync) = loaded(text);
        ds.features = Vec::new().into();
        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        assert!(error.contains("no geometry is left to bound"), "{error}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn renamed_properties_are_reported_and_an_empty_schema_is_refused() {
        let (_dir, path, mut ds, sync) = loaded(SOURCE);
        ds.fields.first_mut().unwrap().name = "new_owner".into();
        let published = geojson(&ds, &path, &sync).unwrap();
        assert_eq!(published.notes.len(), 1);
        assert!(published.notes.first().unwrap().contains("1 properties left out"));
        assert!(published.notes.first().unwrap().contains("owner"));
        let written = std::fs::read_to_string(&path).unwrap();
        let sync = Synced { files: published.files, rows: published.rows, native: None };
        ds.features = Vec::new().into();
        assert!(geojson(&ds, &path, &sync).err().unwrap().to_string().contains("empty collection has no schema"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), written);
    }

    /// Changes the real source as its first row digest starts, after the initial fingerprint
    /// check. The final source check must keep those external bytes rather than place the stage.
    #[test]
    fn a_source_changed_during_validation_is_not_overwritten() {
        struct ChangedDuringRead {
            path: std::path::PathBuf,
            text: String,
            changed: std::sync::atomic::AtomicBool,
        }
        impl crate::progress::Probe for ChangedDuringRead {
            fn cancelled(&self) -> bool {
                false
            }
            /// Simulates another writer when row hashing starts after the initial file check.
            fn begin(&self, total: u64) {
                if total == 1 && !self.changed.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    std::fs::write(&self.path, &self.text).unwrap();
                }
            }
            fn advance(&self, _: u64) {}
        }
        let (_dir, path, mut ds, sync) = loaded(SOURCE);
        rename_owner(&mut ds, "Jones");
        let text = SOURCE.replace("Smith", "Other");
        {
            let probe = std::sync::Arc::new(ChangedDuringRead { path: path.clone(), text: text.clone(), changed: false.into() });
            let _installed = crate::progress::install(Some(probe));
            assert!(geojson(&ds, &path, &sync).err().unwrap().to_string().contains("changed since"));
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn external_feature_ids_survive_edits_but_refuse_row_changes() {
        let text = SOURCE.replace("\"properties\":", "\"id\":\"parcel-17\",\"properties\":");
        let (_dir, path, mut ds, sync) = loaded(&text);
        rename_owner(&mut ds, "Jones");
        let out = geojson(&ds, &path, &sync).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("parcel-17"));
        let sync = Synced { files: out.files, rows: out.rows, native: None };
        ds.features = Vec::new().into();
        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        assert!(error.contains("feature ids"), "{error}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), written);
    }

    #[test]
    fn mixed_property_shapes_refuse_row_changes() {
        let text = r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]}},{"type":"Feature","properties":null,"geometry":{"type":"Point","coordinates":[3,4]}}]}"#;
        let (_dir, path, mut ds, sync) = loaded(text);
        assert!(ds.fields.is_empty());
        ds.features = ds.features.iter().skip(1).cloned().collect::<Vec<_>>().into();
        let error = geojson(&ds, &path, &sync).err().unwrap().to_string();
        assert!(error.contains("mix absent, null and empty properties"), "{error}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }

    /// Nesting is bounded as serde_json bounds a whole parse (127 containers), and a far deeper
    /// file, at the top or inside a collection's feature, is refused without overflowing the stack.
    #[test]
    fn deep_nesting_is_refused_without_overflow() {
        let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        for (n, fits) in [(127, true), (128, false)] {
            assert_eq!(unique_keys(&nested(n), 0).is_ok(), fits, "{n}");
            assert_eq!(serde_json::from_str::<Json>(&nested(n)).is_ok(), fits, "{n}");
        }
        let deep = nested(100_000);
        let collection = format!(r#"{{"type":"FeatureCollection","features":[{deep}]}}"#);
        for text in [deep.as_str(), collection.as_str()] {
            let Some(Stop::Refused(error)) = Outline::of(text).err() else { panic!("not refused") };
            assert!(error.contains("nest deeper than 127 levels"), "{error}");
        }
    }

    /// The stage is taken as written only when it holds exactly the bytes, no more and no fewer.
    #[test]
    fn holds_needs_the_same_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stage");
        std::fs::write(&path, b"abc").unwrap();
        assert!(holds(&path, b"abc").unwrap());
        for other in [&b"abd"[..], b"ab", b"abcd", b""] {
            assert!(!holds(&path, other).unwrap(), "{other:?}");
        }
    }

    #[test]
    fn a_single_feature_and_bare_geometry_keep_their_document_type() {
        for text in [
            r#"{"type":"Feature","properties":{"owner":"Smith"},"geometry":{"type":"Point","coordinates":[1,2]}}"#,
            r#"{"type":"Point","coordinates":[1,2]}"#,
        ] {
            let (_dir, path, mut ds, sync) = loaded(text);
            let mut rows: Vec<_> = ds.features.iter().cloned().collect();
            rows.first_mut().unwrap().geometry = Some(crate::Geometry::Point(crate::Coord::new(3.0, 4.0)));
            ds.features = rows.into();
            geojson(&ds, &path, &sync).unwrap();
            let original: Json = serde_json::from_str(text).unwrap();
            let written: Json = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(written.get("type"), original.get("type"));
        }
    }
}
