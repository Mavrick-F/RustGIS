//! The one thread that changes anything. It runs each edit as the command the desktop app runs for
//! it, under a scope that allows edits of the project and nothing else, keeps the result in the
//! store, and then publishes the layers as they are now ([`crate::world`]). Readers never wait for
//! it, and see all of a request's edits or none.
//!
//! The commands run on a workbench: a second `Session` of the same project whose layers hold only
//! the feature being edited and those its vertices may meet. A command on a map looks at the whole
//! layer (to snap to what is there, to count what Undo holds), which took half a second a feature
//! on half a million parcels; the layer's design, its rules, domains and coordinate system, is all
//! an edit's outcome depends on, and the workbench has it. The feature is then put in the layer.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, RwLock, mpsc};

use rustgis_data::esrijson::{self, EsriType};
use rustgis_data::loss::LossCode;
use rustgis_data::raster::Crs;
use rustgis_data::{Dataset, Date, DateTime, Feature, FieldType, Geometry, Value, ValueRef};
use rustgis_engine::policy::{AgentAccess, Effect, Effects, Revocation, Scope};
use rustgis_engine::{Project, Session};
use serde_json::{Map as Object, Value as Json, json};
use sha2::{Digest, Sha256};

use crate::store::{Attachment, Change, Store};
use crate::world::{self, Own, Said, Served, World};

/// A feature named by a client.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Oid(i64),
    Gid(String),
}

/// An attachment to add, or a new file for one.
#[derive(Clone, Debug, Default)]
pub struct File {
    /// The attachment's own global id, when the client made one.
    pub gid: Option<String>,
    pub name: String,
    pub content_type: String,
    pub keywords: String,
    pub bytes: Vec<u8>,
}

/// One layer's part of a request.
#[derive(Clone, Debug, Default)]
pub struct LayerEdits {
    pub at: usize,
    /// Esri JSON features.
    pub adds: Vec<Json>,
    pub updates: Vec<Json>,
    pub deletes: Vec<Key>,
    pub attach: Vec<(Key, File)>,
    /// New files for attachments, by feature and attachment id.
    pub reattach: Vec<(Key, i64, File)>,
    pub detach: Vec<(Key, i64)>,
}

#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub layers: Vec<LayerEdits>,
    pub who: String,
    /// All or nothing.
    pub rollback: bool,
    /// Features are named, and added, by global id.
    pub by_gid: bool,
    /// The replica that sends it, which isn't sent it back.
    pub replica: Option<String>,
}

/// What became of one edit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Done {
    pub oid: Option<i64>,
    pub gid: Option<String>,
    pub error: Option<(i64, String)>,
}

#[derive(Clone, Debug, Default)]
pub struct LayerDone {
    pub at: usize,
    pub adds: Vec<Done>,
    pub updates: Vec<Done>,
    pub deletes: Vec<Done>,
    pub attach: Vec<Done>,
    pub reattach: Vec<Done>,
    pub detach: Vec<Done>,
}

impl LayerDone {
    fn each(&mut self) -> impl Iterator<Item = &mut Done> {
        let lists = [&mut self.adds, &mut self.updates, &mut self.deletes, &mut self.attach, &mut self.reattach, &mut self.detach];
        lists.into_iter().flatten()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub layers: Vec<LayerDone>,
    pub generation: i64,
    pub moment: i64,
    pub losses: Vec<Said>,
}

/// Esri's codes for an edit that failed.
const FAILED: i64 = 1000;
const ROLLED_BACK: i64 = 1003;
const NOT_FOUND: i64 = 1019;

pub fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

pub fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|e| format!("the system gives no random bytes: {e}"))?;
    Ok(bytes)
}

struct Always;

impl Revocation for Always {
    fn allows(&self, effects: Effects) -> bool {
        // An edit of the project held in memory: nothing that reaches a file, a network, an
        // account or another program, whatever a project's own rules ask for.
        effects == Effects::NONE || effects == Effects::NONE.with(Effect::Edits)
    }
}

struct Layer {
    id: u32,
    own: Own,
    next_oid: i64,
    edited_at: i64,
}

pub struct Writer {
    /// The project whole, with the edits in it.
    session: Session,
    bench: Session,
    layers: Vec<Layer>,
    store: Store,
    world: Arc<RwLock<Arc<World>>>,
}

/// What to serve.
pub enum Source<'a> {
    Sample,
    File(&'a Path),
}

/// What was said while opening: layers not served, losses, settings.
pub type Notes = Vec<String>;

/// Opens the project or data file, without the edits.
fn open_session(source: &Source<'_>, notes: &mut Notes) -> Result<(Session, String), String> {
    let (session, seed) = match source {
        Source::Sample => (Session::new(rustgis_engine::sample::world_project()), "sample".to_string()),
        Source::File(path) => {
            let name = path.to_string_lossy().into_owned();
            let mut s = Session::new(Project::default());
            let mark = s.notice_mark();
            let run = if rustgis_engine::project::is_project_file(&name) {
                s.run("project.open", &json!({"path": name}))
            } else {
                s.run("layer.addData", &json!({"path": name}))
            };
            run.map_err(|e| format!("{name}: {e}"))?;
            notes.extend(s.notices_since(mark).iter().map(|n| n.text.clone()));
            let mut file = std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
            let mut hash = Sha256::new();
            let mut chunk = vec![0u8; 1 << 20];
            loop {
                let n = std::io::Read::read(&mut file, &mut chunk).map_err(|e| format!("{name}: {e}"))?;
                if n == 0 {
                    break;
                }
                hash.update(chunk.get(..n).unwrap_or_default());
            }
            (s, hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
        }
    };
    Ok((session, seed))
}

/// Puts a layer's kept edits on the project's rows.
fn replay(ds: &mut Dataset, own: &Own, edits: Vec<crate::store::Edited>) -> Result<(), String> {
    let mut gone = Vec::new();
    for e in edits {
        let row = world::row_of(ds, own.oid, e.oid);
        if e.deleted {
            gone.extend(row);
            continue;
        }
        let bad = |what: &str| format!("the server's database: {what} of feature {} of {} can't be read", e.oid, ds.name);
        let attrs: Vec<Json> = serde_json::from_str(e.attrs.as_deref().unwrap_or("[]")).map_err(|_| bad("the values"))?;
        if attrs.len() != ds.fields.len() {
            return Err(bad("the values"));
        }
        let values: Vec<Value> = ds.fields.iter().zip(&attrs).map(|(f, v)| kept_value(v, f.ty)).collect();
        let geometry: Option<Geometry> = e.geometry.as_deref().map(serde_json::from_str).transpose().map_err(|_| bad("the geometry"))?;
        match row {
            Some(row) => {
                for (field, v) in values.into_iter().enumerate() {
                    if ds.features.value(row, field) != v.view() {
                        ds.features.set_value(row, field, v);
                    }
                }
                if geometry.is_some() {
                    ds.features.set_geometry(row, geometry, &mut rustgis_data::ZmDrops::default());
                }
            }
            None => ds.push(geometry, values),
        }
    }
    if !gone.is_empty() {
        let mut row = 0;
        ds.features.retain_rows(|_| {
            row += 1;
            gone.binary_search(&(row - 1)).is_err()
        });
    }
    Ok(())
}

/// A value as [`keep_value`] kept it.
fn kept_value(v: &Json, ty: FieldType) -> Value {
    match (ty, v) {
        (_, Json::Null) => Value::Null,
        (FieldType::Integer, v) => v.as_i64().map_or(Value::Null, Value::Int),
        (FieldType::Double, Json::String(s)) => s.parse().map_or(Value::Null, Value::Float),
        (FieldType::Double, v) => v.as_f64().map_or(Value::Null, Value::Float),
        (FieldType::Boolean, v) => v.as_bool().map_or(Value::Null, Value::Bool),
        (FieldType::Text, v) => v.as_str().map_or(Value::Null, |s| Value::Text(s.to_string())),
        (FieldType::Date, v) => v.as_str().and_then(Date::parse).map_or(Value::Null, Value::Date),
        (FieldType::DateTime, v) => v.as_str().and_then(DateTime::parse).map_or(Value::Null, Value::DateTime),
    }
}

fn keep_value(v: ValueRef<'_>) -> Json {
    match v {
        ValueRef::Null => Json::Null,
        ValueRef::Int(n) => json!(n),
        ValueRef::Float(n) if n.is_finite() => json!(n),
        ValueRef::Float(n) => json!(n.to_string()),
        ValueRef::Bool(b) => json!(b),
        ValueRef::Text(t) => json!(t),
        ValueRef::Date(d) => json!(d.to_string()),
        ValueRef::DateTime(t) => json!(t.to_string()),
    }
}

impl Writer {
    /// Opens a project with its kept edits. With `fresh`, edits kept for a project that has since
    /// changed are refused by name rather than put on rows they weren't made to.
    pub fn open(source: &Source<'_>, store: Store) -> Result<(Writer, Arc<RwLock<Arc<World>>>, Notes), String> {
        let mut notes = Notes::new();
        let (mut session, seed) = open_session(source, &mut notes)?;
        let others = session.project.maps.len().saturating_sub(1);
        if others > 0 {
            notes.push(format!("only the project's open map is served; {others} other map(s) are not"));
        }
        let tables = session.project.tables.len();
        if tables > 0 {
            notes.push(format!("{tables} standalone table(s) are not served"));
        }
        // A large file is opened a view at a time, which suits a window and not a server.
        let in_place: Vec<u32> = session.map().layers.iter().filter(|l| l.dataset.windowed && !l.graphics).map(|l| l.id).collect();
        for id in in_place {
            // One that can't be loaded is named with the layers not served, below.
            if let Err(e) = session.run("layer.loadAll", &json!({"layer": id})) {
                notes.push(e);
            }
        }
        let title = session.map().name.clone();
        let (mut layers, mut prints) = (Vec::new(), String::new());
        for l in &mut session.map_mut().layers {
            if let Some(why) = world::refused(l) {
                notes.push(format!("layer '{}' is not served: {why}", l.name));
                continue;
            }
            prints.push_str(&format!("{}:{};", l.id, world::fingerprint(&l.dataset)));
            let own = world::add_own_fields(&mut l.dataset, &seed, l.id).map_err(|e| format!("{}: {e}", l.name))?;
            let first_free = i64::try_from(l.dataset.features.len()).unwrap_or(i64::MAX - 1) + 1;
            replay(&mut l.dataset, &own, store.edited(l.id)?)?;
            l.selection.clear();
            l.touch_geometry();
            let kept = |key: &str| store.meta(&format!("{key}:{}", l.id)).map(|v| v.and_then(|v| v.parse::<i64>().ok()));
            layers.push(Layer {
                id: l.id,
                own,
                next_oid: kept("next")?.unwrap_or(first_free).max(first_free),
                edited_at: kept("edited")?.unwrap_or(0),
            });
        }
        let print = format!("{seed};{prints}");
        match store.meta("project")? {
            Some(kept) if kept != print && store.any_edited()? => {
                return Err("the project has changed since the edits in the server's database were made, so they can't be put on it: \
                            export them from the project as it was (rustgis-server export), or start with another --db"
                    .into());
            }
            Some(kept) if kept == print => {}
            _ => store.set_meta("project", &print)?,
        }
        if layers.is_empty() {
            return Err(format!("no layer can be served{}", notes.iter().map(|n| format!("\n  {n}")).collect::<String>()));
        }
        let bench = bench_of(&session, &layers, &mut notes)?;
        let generation = store.meta("generation")?.and_then(|g| g.parse().ok()).unwrap_or(0);
        let mut world = World { title, layers: Vec::new(), generation };
        for (at, l) in layers.iter().enumerate() {
            let layer = session.map().layer(l.id).ok_or("a layer went away")?;
            let served = Served::of(at, layer, l.own, l.edited_at, None).map_err(|e| format!("{}: {e}", layer.name))?;
            notes.extend(served.losses.iter().map(|s| format!("layer '{}': {} [{}]", layer.name, s.text, s.code.spec().id)));
            // A name for addresses: the layer's, plain, and its own.
            let plain: String = served.name.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
            let plain = if plain.trim_matches('-').is_empty() { "layer".to_string() } else { plain.trim_matches('-').to_string() };
            let taken = |n: &str| world.layers.iter().any(|l| l.slug == n);
            let slug = if taken(&plain) { (2..).map(|n| format!("{plain}-{n}")).find(|n| !taken(n)).unwrap_or(plain) } else { plain };
            world.layers.push(Arc::new(Served { slug, ..served }));
        }
        let world = Arc::new(RwLock::new(Arc::new(world)));
        Ok((Writer { session, bench, layers, store, world: world.clone() }, world, notes))
    }

    /// Writes the project with the edits in it to a new file, without the server's own columns
    /// unless `keep_own`.
    pub fn export(mut self, to: &Path, keep_own: bool) -> Result<(), String> {
        if to.exists() {
            return Err(format!("{} exists already: give a new file's name", to.display()));
        }
        if !keep_own {
            for own in &self.layers {
                let Some(l) = self.session.map_mut().layer_mut(own.id) else { continue };
                while l.dataset.fields.len() > own.own.oid {
                    l.dataset.fields.pop();
                    l.dataset.features.remove_column(l.dataset.fields.len());
                }
            }
        }
        self.session.run("project.save", &json!({"path": to.to_string_lossy()})).map(|_| ())
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    fn current(&self) -> Arc<World> {
        self.world.read().map(|w| w.clone()).unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Runs one command as an edit asked for over the network.
    fn command(&mut self, who: &str, id: &str, params: &Json) -> Result<Json, String> {
        let scope = Scope::agent(AgentAccess::Refuse, true, "server", Some(who.to_string()), Arc::new(Always));
        self.bench.with_scope(scope, |s| s.run(id, params))?
    }

    /// Makes a request's edits, keeps them and publishes them. An `Err` is a failure of the
    /// server's own, and nothing is changed; an edit refused is in the outcome.
    pub fn apply(&mut self, batch: &Batch) -> Result<Outcome, String> {
        let before = self.current();
        let numbers: Vec<(i64, i64)> = self.layers.iter().map(|l| (l.next_oid, l.edited_at)).collect();
        self.store.begin()?;
        let mark = self.bench.notice_mark();
        let mut work =
            Work { generation: before.generation + 1, at: now_ms(), losses: BTreeMap::new(), changed: false, gids: HashMap::new() };
        let mut result = self.make(batch, &mut work);
        for n in self.bench.notices_since(mark) {
            if let Some(code) = n.loss() {
                work.lose(code, 1, &n.text);
            }
        }
        let failed = result.as_mut().is_ok_and(|done| done.iter_mut().any(|l| l.each().any(|d| d.error.is_some())));
        let undo = result.is_err() || (failed && batch.rollback) || !work.changed;
        if !undo {
            let kept = self
                .store
                .set_meta("generation", &work.generation.to_string())
                .and_then(|()| {
                    self.layers.iter().try_for_each(|l| {
                        self.store.set_meta(&format!("next:{}", l.id), &l.next_oid.to_string())?;
                        self.store.set_meta(&format!("edited:{}", l.id), &l.edited_at.to_string())
                    })
                })
                .and_then(|()| self.publish(batch, &before, work.generation))
                .and_then(|world| self.store.commit().map(|()| world));
            match kept {
                Ok(world) => match self.world.write() {
                    Ok(mut held) => *held = Arc::new(world),
                    Err(poisoned) => *poisoned.into_inner() = Arc::new(world),
                },
                Err(e) => result = Err(e),
            }
        }
        if undo || result.is_err() {
            self.store.roll_back();
            // The layers as they were served are the layers as they were.
            for (own, served) in self.layers.iter().zip(&before.layers) {
                if let Some(l) = self.session.map_mut().layer_mut(own.id) {
                    l.dataset = served.data.clone();
                }
            }
            for (l, (next, edited)) in self.layers.iter_mut().zip(numbers) {
                (l.next_oid, l.edited_at) = (next, edited);
            }
        }
        // Undo is the desktop's: the server's way back is the store.
        self.bench.clear_history();
        let mut layers = result?;
        if failed && batch.rollback {
            work.losses.clear();
            for d in layers.iter_mut().flat_map(LayerDone::each).filter(|d| d.error.is_none()) {
                d.error = Some((ROLLED_BACK, "Operation rolled back.".into()));
            }
        }
        let generation = if undo { before.generation } else { work.generation };
        let losses = work
            .losses
            .into_iter()
            .map(|(_, (code, n, text))| Said { code, text: if n > 1 { format!("{text} (and {} more like it)", n - 1) } else { text } });
        Ok(Outcome { layers, generation, moment: work.at, losses: losses.collect() })
    }

    /// The layers as they are after a batch.
    fn publish(&self, batch: &Batch, before: &World, generation: i64) -> Result<World, String> {
        let mut world = World { generation, ..before.clone() };
        for (slot, own) in world.layers.iter_mut().zip(&self.layers) {
            if batch.layers.iter().any(|e| e.at == slot.at) {
                let layer = self.session.map().layer(own.id).ok_or("a layer went away")?;
                *slot = Arc::new(Served::of(slot.at, layer, own.own, own.edited_at, Some(slot))?);
            }
        }
        Ok(world)
    }

    fn make(&mut self, batch: &Batch, work: &mut Work) -> Result<Vec<LayerDone>, String> {
        let mut out = Vec::new();
        for e in &batch.layers {
            let mut done = LayerDone { at: e.at, ..LayerDone::default() };
            for f in &e.adds {
                done.adds.push(self.add(e.at, f, batch, work)?);
            }
            for f in &e.updates {
                done.updates.push(self.update(e.at, f, batch, work)?);
            }
            if !e.deletes.is_empty() {
                done.deletes = self.delete(e.at, &e.deletes, batch, work)?;
            }
            for (key, file) in &e.attach {
                done.attach.push(self.attach(e.at, key, file, work)?);
            }
            for (key, id, file) in &e.reattach {
                done.reattach.push(self.reattach(e.at, key, *id, file, work)?);
            }
            for (key, id) in &e.detach {
                done.detach.push(self.detach(e.at, key, *id, work)?);
            }
            out.push(done);
        }
        Ok(out)
    }

    fn dataset(&self, at: usize) -> Result<(&Dataset, &Layer), String> {
        let own = self.layers.get(at).ok_or("no such layer")?;
        Ok((&self.session.map().layer(own.id).ok_or("a layer went away")?.dataset, own))
    }

    fn row(&self, at: usize, key: &Key, work: &mut Work) -> Result<Option<usize>, String> {
        let (ds, own) = self.dataset(at)?;
        let oid = match key {
            Key::Oid(oid) => Some(*oid),
            // Every global id is looked at once for a request, however many it names.
            Key::Gid(gid) => {
                let of_layer = || {
                    let oids = ds.features.column(own.own.oid);
                    let gids = ds.features.column(own.own.gid);
                    oids.zip(gids)
                        .filter_map(
                            |(o, g)| if let (ValueRef::Int(o), ValueRef::Text(g)) = (o, g) { Some((g.to_string(), o)) } else { None },
                        )
                        .collect()
                };
                work.gids.entry(at).or_insert_with(of_layer).get(gid).copied()
            }
        };
        Ok(oid.and_then(|oid| world::row_of(ds, own.own.oid, oid)))
    }

    /// The ids of a row, for an answer.
    fn ids(&self, at: usize, row: usize) -> Result<(i64, String), String> {
        let (ds, own) = self.dataset(at)?;
        let oid = if let ValueRef::Int(n) = ds.features.value(row, own.own.oid) { n } else { 0 };
        Ok((oid, ds.features.value(row, own.own.gid).as_str().unwrap_or_default().to_string()))
    }

    /// Writes the server's own columns of a row, keeps the row, and notes the change.
    fn keep(
        &mut self,
        at: usize,
        row: usize,
        own_values: &[(usize, Value)],
        kind: char,
        geometry: bool,
        batch: &Batch,
        work: &mut Work,
    ) -> Result<Done, String> {
        let own = self.layers.get_mut(at).ok_or("no such layer")?;
        own.edited_at = work.at;
        let id = own.id;
        let ds = &mut self.session.map_mut().layer_mut(id).ok_or("a layer went away")?.dataset;
        for (field, v) in own_values {
            ds.features.set_value(row, *field, v.clone());
        }
        let held = ds.features.row(row).ok_or("a row went away")?;
        let attrs = Json::Array(held.values().map(keep_value).collect()).to_string();
        let shape = held.geometry().filter(|_| geometry).map(serde_json::to_string).transpose().map_err(|e| e.to_string())?;
        let (oid, gid) = self.ids(at, row)?;
        self.store.put_row(id, oid, shape.as_deref(), &attrs)?;
        let change = Change { generation: work.generation, oid, gid: gid.clone(), kind, geometry };
        self.store.put_change(id, &change, &batch.who, work.at, batch.replica.as_deref())?;
        work.changed = true;
        Ok(Done { oid: Some(oid), gid: Some(gid), error: None })
    }

    fn add(&mut self, at: usize, feature: &Json, batch: &Batch, work: &mut Work) -> Result<Done, String> {
        let given_gid = attribute(feature, "globalid").and_then(Json::as_str).and_then(world::read_global_id).filter(|_| batch.by_gid);
        let refuse = |code, e: String| Ok(Done { oid: Some(-1), gid: given_gid.clone(), error: Some((code, e)) });
        if batch.by_gid && given_gid.is_none() {
            return refuse(FAILED, "useGlobalIds needs a valid globalId on each added feature".into());
        }
        if let Some(gid) = &given_gid
            && self.row(at, &Key::Gid(gid.clone()), work)?.is_some()
        {
            return refuse(FAILED, format!("a feature has the global id {gid} already"));
        }
        let (ds, own) = self.dataset(at)?;
        let (id, own, oid) = (own.id, own.own, own.next_oid);
        let values = match self.values(at, feature, work) {
            Ok(v) => v,
            Err(e) => return refuse(FAILED, e),
        };
        let geometry = match feature.get("geometry").filter(|g| !g.is_null()) {
            None => Err("a feature of this layer needs a geometry".to_string()),
            Some(g) => lonlat_geojson(ds, self.multipoint(at), g, work).and_then(|g| g.ok_or("the geometry is empty".into())),
        };
        let geometry = match geometry {
            Ok(g) => g,
            Err(e) => return refuse(FAILED, e),
        };
        let attributes: Object<String, Json> = values.iter().map(|(_, name, v)| (name.clone(), v.view().to_json())).collect();
        self.lay_out(at, None, Some(&geometry))?;
        let made = self.command(&batch.who, "edit.addFeature", &json!({"layer": id, "geometry": geometry, "attributes": attributes}));
        if let Err(e) = made {
            return refuse(FAILED, e);
        }
        let made = self.taken(id)?;
        say_nulled(&made, &values, work);
        let ds = &mut self.session.map_mut().layer_mut(id).ok_or("a layer went away")?.dataset;
        let row = ds.features.len();
        ds.features.push_row(made);
        if let Some(l) = self.layers.get_mut(at) {
            l.next_oid += 1;
        }
        let gid = match given_gid {
            Some(gid) => gid,
            None => world::global_id(random()?, 4),
        };
        let now = moment(work.at);
        let own_values = [
            (own.oid, Value::Int(oid)),
            (own.gid, Value::Text(gid)),
            (own.created, now.clone()),
            (own.creator, Value::Text(batch.who.clone())),
            (own.edited, now),
            (own.editor, Value::Text(batch.who.clone())),
        ];
        if let (Some(gids), Some((_, Value::Text(gid)))) = (work.gids.get_mut(&at), own_values.get(1)) {
            gids.insert(gid.clone(), oid);
        }
        self.keep(at, row, &own_values, 'a', true, batch, work)
    }

    fn update(&mut self, at: usize, feature: &Json, batch: &Batch, work: &mut Work) -> Result<Done, String> {
        let (ds, own) = self.dataset(at)?;
        let (id, own) = (own.id, own.own);
        let oid_name = ds.fields.get(own.oid).map_or("objectid", |f| f.name.as_str());
        let key = if batch.by_gid {
            attribute(feature, "globalid").and_then(Json::as_str).and_then(world::read_global_id).map(Key::Gid)
        } else {
            attribute(feature, oid_name).and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok())).map(Key::Oid)
        };
        let Some(key) = key else {
            let which = if batch.by_gid { "globalId" } else { oid_name };
            return Ok(Done { oid: Some(-1), gid: None, error: Some((FAILED, format!("an update needs the feature's {which}"))) });
        };
        let named = |error: Option<(i64, String)>| match &key {
            Key::Oid(oid) => Done { oid: Some(*oid), gid: None, error },
            Key::Gid(gid) => Done { oid: None, gid: Some(gid.clone()), error },
        };
        let Some(row) = self.row(at, &key, work)? else { return Ok(named(Some((NOT_FOUND, "The feature does not exist.".into())))) };
        let values = match self.values(at, feature, work) {
            Ok(v) => v,
            Err(e) => return Ok(named(Some((FAILED, e)))),
        };
        // A geometry of null or left out leaves the feature's as it is.
        let geometry = match feature.get("geometry").filter(|g| !g.is_null()) {
            None => None,
            Some(g) => match lonlat_geojson(ds, self.multipoint(at), g, work) {
                Ok(Some(g)) => Some(g),
                Ok(None) => return Ok(named(Some((FAILED, "the geometry is empty: a feature of this layer needs one".into())))),
                Err(e) => return Ok(named(Some((FAILED, e)))),
            },
        };
        let changed: Vec<_> = values.into_iter().filter(|(field, _, v)| ds.features.value(row, *field) != v.view()).collect();
        let was = ds.features.row(row).map(|r| r.to_feature()).ok_or("a row went away")?;
        let moved = geometry.is_some();
        self.lay_out(at, Some(was), geometry.as_ref())?;
        let on = self.bench.map().layer(id).ok_or("a layer went away")?.dataset.features.len().saturating_sub(1);
        let mut steps: Vec<(&str, Json)> = Vec::new();
        steps.extend(geometry.map(|g| ("edit.setGeometry", json!({"layer": id, "row": on, "geometry": g}))));
        steps.extend(
            changed
                .iter()
                .map(|(_, name, v)| ("edit.setValue", json!({"layer": id, "row": on, "field": name, "value": v.view().to_json()}))),
        );
        // One of several steps refused leaves the feature as it was: only the workbench has it.
        for (command, params) in &steps {
            if let Err(e) = self.command(&batch.who, command, params) {
                return Ok(named(Some((FAILED, e))));
            }
        }
        let made = self.taken(id)?;
        say_nulled(&made, &changed, work);
        let ds = &mut self.session.map_mut().layer_mut(id).ok_or("a layer went away")?.dataset;
        // Only what changed is written, a rule's own changes too: a write copies its part of a column.
        for (field, v) in made.as_row().values().enumerate() {
            if ds.features.value(row, field) != v {
                ds.features.set_value(row, field, v.to_value());
            }
        }
        if moved {
            ds.features.set_shape(row, made.as_row().shape(), &mut rustgis_data::ZmDrops::default());
        }
        let own_values = [(own.edited, moment(work.at)), (own.editor, Value::Text(batch.who.clone()))];
        self.keep(at, row, &own_values, 'u', moved, batch, work)
    }

    /// Puts features on the workbench's layer: those near `geometry` (in longitude/latitude, as
    /// GeoJSON), so that a vertex meant to be on one of theirs is written as theirs is, then the
    /// one to be edited, if any, as the last row.
    fn lay_out(&mut self, at: usize, edited: Option<Feature>, geometry: Option<&Json>) -> Result<(), String> {
        const NEAR: usize = 64;
        let id = self.layers.get(at).ok_or("no such layer")?.id;
        let real = &self.session.map().layer(id).ok_or("a layer went away")?.dataset;
        let highest = real.features.highest_id();
        let served = self.current().layer(at).cloned().ok_or("no such layer")?;
        let mut rows = Vec::new();
        if let Some(g) = geometry.and_then(rustgis_data::io::geometry_from_geojson).filter(|_| !served.data.edits_in_lonlat()) {
            let around = Crs::LonLat.to(served.crs())?.extent(&g.extent()).padded(0.001, 0.0);
            let own = edited.as_ref().map(|f| f.as_row().id());
            let near = served.boxes.iter().enumerate().filter(|(_, b)| !b.is_empty() && b.intersects(&around)).map(|(row, _)| row);
            rows.extend(
                near.filter_map(|row| served.data.features.row(row)).filter(|r| Some(r.id()) != own).take(NEAR).map(|r| r.to_feature()),
            );
        }
        let l = self.bench.map_mut().layer_mut(id).ok_or("a layer went away")?;
        l.dataset.features.truncate_rows(0);
        // A new feature gets the id it would in the layer.
        l.dataset.features.keep_ids_above(highest);
        l.dataset.features.extend_rows(rows.into_iter().chain(edited));
        l.selection.clear();
        l.touch_geometry();
        Ok(())
    }

    /// The last row on the workbench's layer.
    fn taken(&self, id: u32) -> Result<Feature, String> {
        let features = &self.bench.map().layer(id).ok_or("a layer went away")?.dataset.features;
        features.row(features.len().wrapping_sub(1)).map(|r| r.to_feature()).ok_or_else(|| "a row went away".into())
    }

    fn delete(&mut self, at: usize, keys: &[Key], batch: &Batch, work: &mut Work) -> Result<Vec<Done>, String> {
        let id = self.dataset(at)?.1.id;
        let mut done = Vec::new();
        let mut rows = std::collections::BTreeSet::new();
        for key in keys {
            done.push(match self.row(at, key, work)? {
                Some(row) if rows.insert(row) => {
                    let (oid, gid) = self.ids(at, row)?;
                    Done { oid: Some(oid), gid: Some(gid), error: None }
                }
                _ => {
                    let (oid, gid) = match key {
                        Key::Oid(oid) => (Some(*oid), None),
                        Key::Gid(gid) => (None, Some(gid.clone())),
                    };
                    Done { oid, gid, error: Some((NOT_FOUND, "The feature does not exist.".into())) }
                }
            });
        }
        if rows.is_empty() {
            return Ok(done);
        }
        let going: Vec<Feature> = {
            let ds = self.dataset(at)?.0;
            rows.iter().filter_map(|&r| ds.features.row(r)).map(|r| r.to_feature()).collect()
        };
        self.lay_out(at, None, None)?;
        // `edit.delete` takes what is selected on the whole map: only these rows may be.
        for l in &mut self.bench.map_mut().layers {
            l.selection.clear();
        }
        if let Some(l) = self.bench.map_mut().layer_mut(id) {
            l.dataset.features.extend_rows(going);
        }
        let all: Vec<usize> = (0..rows.len()).collect();
        let gone = self
            .command(&batch.who, "select.rows", &json!({"layer": id, "rows": all}))
            .and_then(|_| self.command(&batch.who, "edit.delete", &Json::Null));
        if let Err(e) = gone {
            for d in done.iter_mut().filter(|d| d.error.is_none()) {
                d.error = Some((FAILED, e.clone()));
            }
            return Ok(done);
        }
        let ds = &mut self.session.map_mut().layer_mut(id).ok_or("a layer went away")?.dataset;
        let mut row = 0;
        ds.features.retain_rows(|_| {
            row += 1;
            !rows.contains(&(row - 1))
        });
        for d in done.iter().filter(|d| d.error.is_none()) {
            let oid = d.oid.unwrap_or(0);
            self.store.put_deleted(id, oid)?;
            let change = Change { generation: work.generation, oid, gid: d.gid.clone().unwrap_or_default(), kind: 'd', geometry: false };
            self.store.put_change(id, &change, &batch.who, work.at, batch.replica.as_deref())?;
        }
        if let Some(l) = self.layers.get_mut(at) {
            l.edited_at = work.at;
        }
        work.changed = true;
        Ok(done)
    }

    fn attach(&mut self, at: usize, key: &Key, file: &File, work: &mut Work) -> Result<Done, String> {
        let id = self.dataset(at)?.1.id;
        let Some(row) = self.row(at, key, work)? else {
            return Ok(Done { oid: Some(-1), gid: file.gid.clone(), error: Some((NOT_FOUND, "The feature does not exist.".into())) });
        };
        let (oid, parent) = self.ids(at, row)?;
        let gid = match &file.gid {
            Some(gid) => gid.clone(),
            None => world::global_id(random()?, 4),
        };
        if self.store.attachment_by_gid(id, &gid)?.is_some() {
            return Ok(Done { oid: Some(-1), gid: Some(gid), error: Some((FAILED, "an attachment has that global id already".into())) });
        }
        let a = Attachment {
            id: 0,
            oid,
            gid: gid.clone(),
            parent,
            name: file.name.clone(),
            content_type: file.content_type.clone(),
            keywords: file.keywords.clone(),
            size: 0,
        };
        let made = self.store.put_attachment(id, &a, work.generation, &file.bytes)?;
        work.changed = true;
        Ok(Done { oid: Some(made), gid: Some(gid), error: None })
    }

    fn reattach(&mut self, at: usize, key: &Key, attachment: i64, file: &File, work: &mut Work) -> Result<Done, String> {
        let (id, held) = self.held_attachment(at, key, attachment, work)?;
        let Some(held) = held else { return Ok(no_attachment(attachment)) };
        let a = Attachment { name: file.name.clone(), content_type: file.content_type.clone(), ..held };
        self.store.replace_attachment(id, &a, work.generation, &file.bytes)?;
        work.changed = true;
        Ok(Done { oid: Some(attachment), gid: Some(a.gid), error: None })
    }

    fn detach(&mut self, at: usize, key: &Key, attachment: i64, work: &mut Work) -> Result<Done, String> {
        let (id, held) = self.held_attachment(at, key, attachment, work)?;
        let Some(held) = held else { return Ok(no_attachment(attachment)) };
        self.store.delete_attachment(id, held.oid, attachment)?;
        work.changed = true;
        Ok(Done { oid: Some(attachment), gid: Some(held.gid), error: None })
    }

    fn held_attachment(&self, at: usize, key: &Key, attachment: i64, work: &mut Work) -> Result<(u32, Option<Attachment>), String> {
        let id = self.dataset(at)?.1.id;
        let Some(row) = self.row(at, key, work)? else { return Ok((id, None)) };
        let (oid, _) = self.ids(at, row)?;
        Ok((id, self.store.attachments(id, oid)?.into_iter().find(|a| a.id == attachment)))
    }

    fn multipoint(&self, at: usize) -> bool {
        self.current().layer(at).is_some_and(|l| l.multipoint)
    }

    /// A feature's attributes as values of the layer's own fields, but for the server's columns.
    /// Names the layer doesn't have are counted as lost.
    fn values(&self, at: usize, feature: &Json, work: &mut Work) -> Result<Vec<(usize, String, Value)>, String> {
        let world = self.current();
        let served = world.layer(at).ok_or("no such layer")?;
        let Some(given) = feature.get("attributes").filter(|a| !a.is_null()) else { return Ok(Vec::new()) };
        let given = given.as_object().ok_or("a feature's attributes are a JSON object")?;
        let (ds, own) = self.dataset(at)?;
        let mut out: Vec<(usize, String, Value)> = Vec::new();
        for (name, v) in given {
            let Some(field) = ds.fields.iter().position(|f| f.name.eq_ignore_ascii_case(name)) else {
                work.lose(LossCode::DroppedExtraAttributes, 1, &format!("the layer has no field '{name}': its value was not kept"));
                continue;
            };
            let Some(f) = ds.fields.get(field).filter(|_| field < own.own.oid) else { continue };
            let zoned = f.ty == FieldType::DateTime
                && ds
                    .features
                    .column(field)
                    .find_map(|v| if let ValueRef::DateTime(t) = v { Some(t.offset().is_some()) } else { None })
                    .unwrap_or(false);
            let ty = served.types.get(field).copied().unwrap_or(EsriType::String);
            let v = in_value(v, f.ty, ty, zoned).map_err(|e| format!("field '{}': {e}", f.name))?;
            let most = served.lengths.get(field).copied().unwrap_or(usize::MAX);
            if let Value::Text(t) = &v
                && t.chars().count() > most
            {
                return Err(format!("field '{}': the text is longer than the {most} characters the field takes", f.name));
            }
            if !out.iter().any(|(at, _, _)| *at == field) {
                out.push((field, f.name.clone(), v));
            }
        }
        Ok(out)
    }
}

/// Says a value that is now held as null though it was given: never lost unsaid.
fn say_nulled(made: &Feature, given: &[(usize, String, Value)], work: &mut Work) {
    for (field, name, v) in given {
        if !v.is_null() && made.as_row().value(*field).is_null() {
            work.lose(LossCode::DroppedValue, 1, &format!("field '{name}': the value given is kept as null"));
        }
    }
}

/// The workbench: the project with only the layers served, and none of their features.
fn bench_of(session: &Session, layers: &[Layer], notes: &mut Notes) -> Result<Session, String> {
    let mut project = session.project.clone();
    let map = project.map_mut();
    map.layers.retain(|l| layers.iter().any(|own| own.id == l.id));
    if map.editing.settings.elevation != rustgis_map::design::Elevation::None {
        notes.push("the map gives new features an elevation (edit.elevation): the server doesn't".into());
        map.editing.settings.elevation = rustgis_map::design::Elevation::None;
    }
    for l in &mut map.layers {
        l.dataset.features.truncate_rows(0);
        l.definition_query = None;
        l.selection.clear();
        if l.design.archive.take().is_some() {
            notes.push(format!("layer '{}' keeps an archive of its edits: those made through the server aren't added to it", l.name));
        }
        l.touch_geometry();
    }
    let mut bench = Session::new(project);
    bench.run("edit.enable", &json!({"on": true}))?;
    bench.clear_history();
    Ok(bench)
}

fn no_attachment(id: i64) -> Done {
    Done { oid: Some(id), gid: None, error: Some((NOT_FOUND, "The attachment does not exist.".into())) }
}

fn moment(ms: i64) -> Value {
    DateTime::with_offset(ms.saturating_mul(1000), 0).map_or(Value::Null, Value::DateTime)
}

/// One request's edits under way.
struct Work {
    generation: i64,
    at: i64,
    losses: BTreeMap<&'static str, (LossCode, usize, String)>,
    changed: bool,
    /// Object ids by global id, of the layers asked for by one.
    gids: HashMap<usize, HashMap<String, i64>>,
}

impl Work {
    fn lose(&mut self, code: LossCode, n: usize, text: &str) {
        self.losses.entry(code.spec().id).and_modify(|l| l.1 += n).or_insert_with(|| (code, n, text.to_string()));
    }
}

/// A feature's attribute by name in any case.
fn attribute<'a>(feature: &'a Json, name: &str) -> Option<&'a Json> {
    feature.get("attributes")?.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// A value a client sent, as the field holds one. What it can't hold is refused, not changed.
pub fn in_value(v: &Json, ty: FieldType, esri: EsriType, zoned: bool) -> Result<Value, String> {
    let number = || v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite());
    let millis = || v.as_i64().or_else(|| v.as_f64().filter(|n| n.abs() < 1e15).map(|n| n as i64));
    let bad = |want: &str| format!("{} isn't {want}", if v.to_string().len() > 60 { "the value".into() } else { v.to_string() });
    if v.is_null() {
        return Ok(Value::Null);
    }
    match ty {
        FieldType::Text => match v {
            Json::String(s) => Ok(Value::Text(s.clone())),
            Json::Number(n) => Ok(Value::Text(n.to_string())),
            _ => Err(bad("text")),
        },
        FieldType::Double => number().map(Value::Float).ok_or_else(|| bad("a number")),
        FieldType::Integer => {
            let whole = v.as_i64().or_else(|| v.as_str()?.trim().parse().ok());
            let whole = whole.or_else(|| number().filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_992.0).map(|n| n as i64));
            let whole = whole.ok_or_else(|| bad("a whole number"))?;
            if esri == EsriType::Integer && i32::try_from(whole).is_err() {
                return Err(bad("a whole number of 32 bits, as the field is described"));
            }
            Ok(Value::Int(whole))
        }
        FieldType::Boolean => match (v.as_bool(), number()) {
            (Some(b), _) => Ok(Value::Bool(b)),
            (_, Some(n)) if n == 0.0 || n == 1.0 => Ok(Value::Bool(n == 1.0)),
            _ => Err(bad("0 or 1")),
        },
        FieldType::DateTime => {
            let read = match v {
                Json::String(s) => DateTime::parse(s.trim()),
                _ => millis()
                    .and_then(|ms| ms.checked_mul(1000))
                    .and_then(|us| if zoned { DateTime::with_offset(us, 0) } else { DateTime::local(us) }),
            };
            read.map(Value::DateTime).ok_or_else(|| bad("a date and time (milliseconds since 1970)"))
        }
        FieldType::Date => {
            let read = match v {
                Json::String(s) => Date::parse(s.trim()),
                _ => millis().and_then(|ms| DateTime::local(ms.checked_mul(1000)?)).filter(|t| t.is_date()).map(|t| t.date()),
            };
            read.map(Value::Date).ok_or_else(|| bad("a day (milliseconds since 1970 at midnight, UTC)"))
        }
    }
}

/// A geometry a client sent, in longitude/latitude as GeoJSON, which the edit commands take;
/// `None` for an empty one. Without a system of its own it is in the layer's.
fn lonlat_geojson(ds: &Dataset, multipoint: bool, g: &Json, work: &mut Work) -> Result<Option<Json>, String> {
    let Some(read) = esrijson::read_geometry(g)? else { return Ok(None) };
    if read.zm > 0 {
        work.lose(LossCode::DroppedZm, read.zm, "a vertex had a height or measure, which was not kept");
    }
    let geometry = match read.geometry {
        Geometry::MultiPoint(points) if !multipoint => match points.as_slice() {
            [one] => Geometry::Point(*one),
            _ => return Err("this layer's features have one point each".into()),
        },
        g => g,
    };
    let from = read.crs.unwrap_or(ds.coord_crs());
    let to = from.to(Crs::LonLat)?;
    let there = to.whole_geometry(&geometry).ok_or("the geometry has a place its coordinate system doesn't reach")?;
    let mut inside = true;
    there.for_each_coord(|c| inside &= c.y.abs() <= 90.0 && c.x.abs() <= 540.0);
    if !inside {
        return Err("the geometry lies outside the world: is its spatialReference right?".into());
    }
    Ok(Some(rustgis_data::io::geometry_to_geojson(&there)))
}

type Job = Box<dyn FnOnce(&mut Writer) + Send>;

/// The way to the writer's thread.
#[derive(Clone)]
pub struct Handle {
    jobs: mpsc::SyncSender<Job>,
}

impl Handle {
    /// Starts the writer on a thread of its own: `open` runs there, as a session stays on the
    /// thread that made it.
    pub fn start<T: Send + 'static>(open: impl FnOnce() -> Result<(Writer, T), String> + Send + 'static) -> Result<(Handle, T), String> {
        let (jobs, work) = mpsc::sync_channel::<Job>(64);
        let (ready, opened) = mpsc::channel();
        let run = move || match open() {
            Ok((mut writer, given)) => {
                if ready.send(Ok(given)).is_ok() {
                    work.into_iter().for_each(|job| job(&mut writer));
                }
            }
            Err(e) => drop(ready.send(Err(e))),
        };
        std::thread::Builder::new()
            .name("writer".into())
            .stack_size(16 << 20)
            .spawn(run)
            .map_err(|e| format!("the writer's thread: {e}"))?;
        let given = opened.recv().map_err(|_| "the writer stopped while opening the project")??;
        Ok((Handle { jobs }, given))
    }

    /// Runs `f` on the writer's thread and waits for what it gives.
    pub fn run<T: Send + 'static>(&self, f: impl FnOnce(&mut Writer) -> T + Send + 'static) -> Result<T, String> {
        let (send, back) = mpsc::channel();
        let job: Job = Box::new(move |w| drop(send.send(f(w))));
        self.jobs.send(job).map_err(|_| "edits are stopped after a failure: restart the server")?;
        back.recv().map_err(|_| "edits are stopped after a failure: restart the server".into())
    }
}
