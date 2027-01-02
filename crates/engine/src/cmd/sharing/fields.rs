//! Which fields a shared web map or web layer holds: those its `fields` gives, and what each file
//! held when this session last wrote it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rustgis_data::loss::LossCode;
use rustgis_data::query::{parse_fields, reads_field};
use rustgis_data::{Field, ValueRef};
use rustgis_map::{Layer, Map, symbology::Renderer};
use serde_json::{Value, json};

use super::{layer_of, map_of, one_symbol, shared_layer, width_expression};
use crate::Session;

/// A field of a shared layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldTick {
    /// Its name in the files, where no two are the same.
    pub name: String,
    /// Its name in the layer.
    own: String,
    /// Whether the files have it.
    pub on: bool,
    /// Whether the layer's symbols are drawn by it, which the page shows even without it.
    pub drawn: bool,
}

/// A shared layer's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerFields {
    pub layer: u32,
    /// The layer's live instance, as Undo can give its id to another.
    instance: u64,
    pub name: String,
    pub fields: Vec<FieldTick>,
}

impl LayerFields {
    fn of(l: &Layer) -> Self {
        let drawn = drawn_by(l);
        let fields = names(&l.dataset.fields).zip(drawn).map(|((own, name), drawn)| FieldTick { name, own, on: true, drawn }).collect();
        Self { layer: l.id, instance: l.instance_id(), name: l.name.clone(), fields }
    }

    /// Whether no field is left out.
    pub fn whole(&self) -> bool {
        self.fields.iter().all(|f| f.on)
    }

    /// Whether the files have the field they name `name`. One the layer got since is only in
    /// those that leave none out.
    fn keeps(&self, name: &str) -> bool {
        self.fields.iter().find(|f| f.name == name).map_or_else(|| self.whole(), |f| f.on)
    }

    fn same_fields(&self, other: &Self) -> bool {
        self.instance == other.instance && self.named().eq(other.named())
    }

    /// Ticks what `was` had ticked. Where it left some out, a field new since isn't ticked, nor are
    /// those named alike when there are more or fewer of them: which is which can't be told.
    pub fn follow(&mut self, was: &Self) {
        let alike = |fields: &[FieldTick], own: &str| fields.iter().filter(|f| f.own == own).count();
        let on = self.fields.iter().map(|f| {
            let same = |w: &&FieldTick| w.own == f.own && w.name == f.name;
            was.whole() || (was.fields.iter().find(same).is_some_and(|w| w.on) && alike(&was.fields, &f.own) == alike(&self.fields, &f.own))
        });
        let on: Vec<bool> = on.collect();
        self.fields.iter_mut().zip(on).for_each(|(f, on)| f.on = on);
    }

    /// Each field's name in the layer and in the files. Both, as a field can come to be written under
    /// the name another was told apart by.
    fn named(&self) -> impl Iterator<Item = (&str, &str)> {
        self.fields.iter().map(|f| (f.own.as_str(), f.name.as_str()))
    }

    /// Whether this is the same layer as `other`, whatever its fields are now.
    pub fn same_layer(&self, other: &Self) -> bool {
        self.instance == other.instance
    }

    fn names(&self) -> Vec<&str> {
        self.fields.iter().filter(|f| f.on).map(|f| f.name.as_str()).collect()
    }

    /// Ticks the fields `given` names only.
    fn choose(&mut self, given: &Value) -> Result<(), String> {
        let wrong = || format!("the \"fields\" of '{}' are a list of its fields' names", self.name);
        let has: Vec<Field> = self.fields.iter().map(|f| Field::new(f.name.as_str(), rustgis_data::FieldType::Text)).collect();
        let mut on = vec![false; has.len()];
        for name in given.as_array().ok_or_else(wrong)? {
            let name = name.as_str().ok_or_else(wrong)?;
            let i = rustgis_data::find_field(&has, name)?.ok_or_else(|| format!("{} has no field '{name}'", self.name))?;
            if let Some(on) = on.get_mut(i) {
                *on = true;
            }
        }
        self.fields.iter_mut().zip(on).for_each(|(f, on)| f.on = on);
        Ok(())
    }
}

/// The fields of every feature layer in a shared file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fields {
    /// The live instance of the map whose layer ids these are.
    map: u64,
    pub layers: Vec<LayerFields>,
    /// Layers not shown, and so not in the file, that fields were given for.
    hidden: Vec<LayerFields>,
}

impl Fields {
    fn all<'a>(m: &Map, layers: impl IntoIterator<Item = &'a Layer>) -> Self {
        Self { map: m.instance_id(), layers: layers.into_iter().map(LayerFields::of).collect(), hidden: Vec::new() }
    }

    fn of_map(m: &Map) -> Self {
        Self::all(m, m.layers.iter().filter(|l| shared_layer("webMap", l) && !l.is_raster()))
    }

    /// Whether `other` has the same layers with the same fields, ticked or not.
    pub fn same_fields(&self, other: &Self) -> bool {
        let same = |a: &[LayerFields], b: &[LayerFields]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same_fields(b));
        self.map == other.map && same(&self.layers, &other.layers) && same(&self.hidden, &other.hidden)
    }

    /// Whether these are of the session's active map.
    pub fn same_map(&self, s: &Session) -> bool {
        self.map == s.map().instance_id()
    }

    fn whole(&self) -> bool {
        self.layers.iter().all(LayerFields::whole)
    }

    fn layer(&self, id: u32) -> Option<&LayerFields> {
        self.layers.iter().find(|l| l.layer == id)
    }

    pub(super) fn keeps(&self, layer: u32, name: &str) -> bool {
        self.layer(layer).is_none_or(|l| l.keeps(name))
    }

    /// Refuses `l`, read whole, where its source's fields aren't those the choice was made from.
    pub(super) fn check_read(&self, l: &Layer) -> Result<(), String> {
        let Some(chosen) = self.layer(l.id).filter(|f| !f.whole()) else { return Ok(()) };
        let read: Vec<_> = names(&l.dataset.fields).collect();
        if chosen.named().eq(read.iter().map(|(own, name)| (own.as_str(), name.as_str()))) {
            return Ok(());
        }
        Err(format!("the fields of {}'s source have changed since it was added: add it again, then choose its fields", l.name))
    }

    /// The `fields` of `share.webMap`, which names the layers some were left out of.
    pub fn given_for_map(&self) -> Value {
        self.layers.iter().chain(&self.hidden).filter(|l| !l.whole()).map(|l| json!({"layer": l.layer, "fields": l.names()})).collect()
    }

    /// These, with what was chosen for layers of `s`'s map `hidden` since, for when they are shown and
    /// the map is saved again.
    pub fn with_hidden(mut self, s: &Session, hidden: &[LayerFields]) -> Self {
        for was in hidden.iter().filter(|_| self.map == s.map().instance_id()) {
            if let Some(l) = s.map().layer(was.layer).filter(|l| l.instance_id() == was.instance) {
                let mut now = LayerFields::of(l);
                now.follow(was);
                self.hidden.push(now);
            }
        }
        self
    }

    /// The `fields` of `share.webLayer`, null for every field.
    pub fn given_for_layer(&self) -> Value {
        self.layers.first().filter(|l| !l.whole()).map_or(Value::Null, |l| json!(l.names()))
    }
}

/// `fields` under the names GeoJSON gives them, which tell apart those named alike.
fn named_as_written(fields: &[Field]) -> Vec<Field> {
    let names = rustgis_data::io::geojson_names(fields);
    fields.iter().zip(names).map(|(f, name)| Field { name: name.into_owned(), ..f.clone() }).collect()
}

/// Each field's name, and the one GeoJSON gives it.
fn names(fields: &[Field]) -> impl Iterator<Item = (String, String)> {
    fields.iter().zip(rustgis_data::io::geojson_names(fields)).map(|(f, name)| (f.name.clone(), name.into_owned()))
}

/// Whether each of `l`'s fields sets the symbols a page draws.
fn drawn_by(l: &Layer) -> Vec<bool> {
    let ds = &l.dataset;
    let named = [l.renderer.field(), l.size_by.as_ref().map(|s| s.field.as_str())];
    let named: Vec<usize> = named.into_iter().flatten().filter_map(|n| ds.field_index(n)).collect();
    let read: Vec<_> = l.renderer.expression().into_iter().chain(l.symbol_by.texts()).filter_map(|e| parse_fields(e, ds).ok()).collect();
    (0..ds.fields.len()).map(|i| named.contains(&i) || read.iter().any(|e| reads_field(e, i))).collect()
}

/// The fields `kind`, shared with `p`, has in its files; `None` for a kind that takes no choice.
pub(super) fn chosen(s: &Session, kind: &str, p: &Value) -> Result<Option<Fields>, String> {
    let given = p.get("fields").filter(|f| !f.is_null());
    match kind {
        "webMap" => {
            let m = map_of(s, p)?;
            let mut fields = Fields::of_map(&m);
            let wrong = "fields is a list: [{\"layer\": name or id, \"fields\": [names]}]";
            let given = given.map_or(Ok([].as_slice()), |g| g.as_array().map(Vec::as_slice).ok_or(wrong))?;
            let mut seen = Vec::new();
            for g in given {
                let l = super::super::given_layer(&m, g, "layer").ok_or(wrong)??;
                if l.is_raster() {
                    return Err(format!("{} is a raster, which has no fields", l.name));
                }
                if seen.contains(&l.id) {
                    return Err(format!("fields gives the layer '{}' twice", l.name));
                }
                seen.push(l.id);
                let names = g.get("fields").unwrap_or(&Value::Null);
                match fields.layers.iter_mut().find(|f| f.layer == l.id) {
                    Some(f) => f.choose(names)?,
                    None => {
                        let mut hidden = LayerFields::of(l);
                        hidden.choose(names)?;
                        fields.hidden.push(hidden);
                    }
                }
            }
            Ok(Some(fields))
        }
        "webLayer" => {
            let mut fields = Fields::all(s.map(), [&layer_of(s, p)?]);
            if let (Some(given), Some(l)) = (given, fields.layers.first_mut()) {
                l.choose(given)?;
            }
            Ok(Some(fields))
        }
        _ => Ok(None),
    }
}

/// What the Share Web Map dialog starts from, or with `layer`, Share Web Layer: each layer with the
/// fields it was last shared with, or every one.
pub fn to_choose(s: &Session, layer: Option<u32>) -> Result<Fields, String> {
    let (kind, p) = layer.map_or(("webMap", Value::Null), |id| ("webLayer", json!({"layer": id})));
    let mut fields = chosen(s, kind, &p)?.ok_or("nothing to choose from")?;
    for l in &mut fields.layers {
        if let Some(was) = s.shared_fields.choices.get(&l.instance) {
            l.follow(was);
        }
    }
    Ok(fields)
}

/// What each web map and web layer written by this session holds, by its file. It follows the
/// files and not the project, so Undo, which leaves the files, doesn't change it.
#[derive(Default)]
pub(crate) struct Written {
    count: u64,
    files: HashMap<PathBuf, (u64, Fields)>,
    /// What each layer, by its live instance, was last shared with in any file.
    choices: HashMap<u64, LayerFields>,
}

/// The file at `path`, however the path is written: by its name on the disk, as `Map.html` and
/// `map.html` can be one file, and links are followed. `None` once it is gone.
fn file(path: &Path) -> Option<PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    return std::fs::canonicalize(path).ok();
    #[cfg(target_arch = "wasm32")]
    Some(path.to_path_buf())
}

impl Written {
    /// Keeps what `kind` was just written to `path` with.
    pub(super) fn record(&mut self, kind: &str, path: &str, fields: Option<Fields>) {
        let Some(mut fields) = fields else { return };
        fields.layers.append(&mut fields.hidden);
        self.choices.extend(fields.layers.iter().map(|l| (l.instance, l.clone())));
        let now = file(Path::new(path)).unwrap_or_else(|| PathBuf::from(path));
        // A file written again under its name in another case can have that name from then on.
        let names: Vec<PathBuf> = self.files.keys().filter(|f| **f == now || file(f).as_ref() == Some(&now)).cloned().collect();
        let was = names.iter().filter_map(|f| self.files.remove(f)).max_by_key(|(n, _)| *n);
        // A layer hidden this time keeps its choice for when it is shown and the map saved again.
        if let Some((_, was)) = was.filter(|(_, was)| kind == "webMap" && was.map == fields.map) {
            let hidden = was.layers.into_iter().filter(|w| !fields.layers.iter().any(|l| l.same_layer(w)));
            let hidden: Vec<_> = hidden.collect();
            fields.layers.extend(hidden);
        }
        self.count += 1;
        self.files.insert(now, (self.count, fields));
    }

    /// The last write of the file at `path`. The disk is asked only when there is something to find.
    fn at(&self, path: &str) -> Option<&(u64, Fields)> {
        if self.files.is_empty() { None } else { self.files.get(&file(Path::new(path))?) }
    }

    /// How many files were written, for [`Self::written_since`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn count(&self) -> u64 {
        self.count
    }

    /// Whether the file at `path` was written since the session had written `count`. Where it is
    /// gone, it can be any written since that is gone too.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn written_since(&self, path: &str, count: u64) -> bool {
        let now = file(Path::new(path));
        self.files.iter().filter(|(_, (n, _))| *n > count).any(|(f, _)| now.as_ref().map_or_else(|| file(f).is_none(), |now| now == f))
    }

    /// The fields of the layers that the file at `path` leaves some out of, as the command that
    /// shares its `kind` takes them; `None` for a kind that takes none, whose file has since replaced
    /// one that did.
    pub(super) fn listed(&self, path: &str, kind: &str) -> Option<Value> {
        let given = match kind {
            "webMap" => Fields::given_for_map,
            "webLayer" => Fields::given_for_layer,
            _ => return None,
        };
        self.at(path).filter(|(_, f)| !f.whole()).map(|(_, f)| given(f))
    }
}

/// Keeps the choice of a share downloaded as `name`, for the dialog to start from.
pub fn downloaded(s: &mut Session, kind: &str, p: &Value, name: &str) {
    if let Ok(fields) = chosen(s, kind, p) {
        s.shared_fields.record(kind, name, fields);
    }
}

/// Gives `q`, which updates the file of a shared item, its fields: those `p` gives, else those the
/// file has. Refused where the layers' fields aren't those someone chose from, and where the file is
/// gone while this session left fields out of any: which it had can't be told from its path.
pub(super) fn again(s: &Session, kind: &str, p: &Value, q: &mut Value) -> Result<(), String> {
    if let Some(given) = p.get("fields").filter(|f| !f.is_null()) {
        q["fields"] = given.clone();
        return Ok(());
    }
    let Some(mut now) = chosen(s, kind, q)? else { return Ok(()) };
    let Some(path) = q.get("path").and_then(Value::as_str) else { return Ok(()) };
    let Some((_, was)) = s.shared_fields.at(path) else {
        if s.shared_fields.files.values().all(|(_, f)| f.whole()) {
            return Ok(());
        }
        return Err(format!(
            "{path} isn't there as this session shared it, and fields may have been left out of it: give \"fields\", or share it again with Share As"
        ));
    };
    if was.whole() {
        return Ok(());
    }
    let same_map = was.map == now.map;
    for l in &mut now.layers {
        let Some(saved) = was.layers.iter().find(|w| same_map && w.same_fields(l)) else {
            return Err(format!(
                "fields were left out when this was shared, and '{}' wasn't in it with the fields it has now: give \"fields\", or share it again with Share As",
                l.name
            ));
        };
        l.follow(saved);
    }
    q["fields"] = if kind == "webMap" { now.given_for_map() } else { now.given_for_layer() };
    Ok(())
}

/// `l` with the fields `fields` keeps, as a web layer's data and style have it, and what the style
/// loses with the others: it can't draw by a field its data lacks, and would give its values away.
pub(super) fn kept(l: &Layer, fields: &Fields) -> (Layer, Vec<String>) {
    let mut out = l.clone();
    let mut lost = Vec::new();
    let Some(ticks) = fields.layer(l.id).filter(|f| !f.whole()) else { return (out, lost) };
    let names = named_as_written(&l.dataset.fields);
    let keep: Vec<bool> = names.iter().map(|f| ticks.keeps(&f.name)).collect();
    // The style takes a name in any case for the first field so named, which the files may name
    // otherwise.
    let exact = |name: &mut String| {
        if let Some(f) = l.dataset.field_index(name).and_then(|i| names.get(i)) {
            name.clone_from(&f.name);
        }
    };
    match &mut out.renderer {
        Renderer::Unique { field, expression: None, .. } | Renderer::Graduated { field, .. } | Renderer::Proportional { field, .. } => {
            exact(field)
        }
        Renderer::Unique { .. } | Renderer::Single(_) => {}
    }
    if let Some(by) = &mut out.size_by {
        exact(&mut by.field);
    }
    exact(&mut out.labels.default.field);
    out.dataset.fields.clone_from(&names);
    for (i, _) in keep.iter().enumerate().rev().filter(|(_, keep)| !**keep) {
        out.dataset.fields.remove(i);
        out.dataset.features.remove_column(i);
    }
    let gone = |name: &str| l.dataset.field_index(name).is_some_and(|i| keep.get(i) == Some(&false));
    if let Some(field) = l.renderer.field().filter(|f| gone(f)) {
        out.renderer = Renderer::Single(one_symbol(&l.renderer, l.geometry_type()));
        lost.push(format!("its classes or sizes by {field}"));
    }
    if let Some(by) = &l.size_by {
        if gone(&by.field) {
            out.size_by = None;
            lost.push(format!("its sizes by {}", by.field));
        } else if width_expression(l) && !width_expression(&out) {
            // The expression isn't in the style either way, and the map doesn't draw these widths.
            out.size_by = None;
            lost.push("its widths by expression".into());
        }
    }
    let label = &l.labels.default;
    if l.labels.enabled && label.visible && gone(&label.field) {
        out.labels.enabled = false;
        lost.push(format!("its labels by {}", label.field));
    }
    (out, lost)
}

/// Whether `l`'s features are numbered in files without some of its fields: their ids can be the
/// values of a database's key, also one edited since. Row numbers, and ids a field kept shows, tell
/// nothing more.
pub(super) fn numbered(l: &Layer, fields: &Fields) -> Result<bool, String> {
    let Some(ticks) = fields.layer(l.id).filter(|f| !f.whole()) else { return Ok(false) };
    let mut keys: Vec<usize> = ticks.fields.iter().enumerate().filter(|(_, f)| f.on).map(|(i, _)| i).collect();
    let mut in_order = true;
    for ((row, f), n) in l.dataset.features.rows().enumerate().zip(1u64..) {
        if row % 4096 == 0 {
            rustgis_data::progress::check().map_err(|e| e.to_string())?;
        }
        in_order &= f.id() == n;
        keys.retain(|i| matches!(f.value(*i), ValueRef::Int(key) if key.cast_unsigned() == f.id()));
        if !in_order && keys.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Says what leaving fields out of `kind`, shared with `p`, did to its style, and which of them
/// its page still shows something of.
pub(super) fn note(s: &mut Session, kind: &str, p: &Value) {
    let Ok(Some(fields)) = chosen(s, kind, p) else { return };
    if kind == "webLayer"
        && let Ok(l) = layer_of(s, p)
    {
        let lost = kept(&l, &fields).1;
        if !lost.is_empty() {
            let text = format!("{}'s style is without {}, as the web layer doesn't have those fields.", l.name, lost.join(", "));
            s.notify_loss(LossCode::ApproximatedStyle, text.into());
        }
    }
    let shown = |l: &LayerFields| {
        let names: Vec<&str> = l.fields.iter().filter(|f| f.drawn && !f.on).map(|f| f.name.as_str()).collect();
        (!names.is_empty()).then(|| format!("{} ({})", l.name, names.join(", ")))
    };
    let shown: Vec<String> = fields.layers.iter().filter_map(shown).collect();
    if !shown.is_empty() {
        s.notify(format!("Fields left out of the page still set its symbols, which can tell their values: {}.", shown.join("; ")), false);
    }
}
