//! The streets of an OpenStreetMap extract, ready to route on: which ways may be walked, cycled or
//! driven, in which directions and how fast, with the vertices they share.
//!
//! [`super::read`] makes layers to look at and holds every node of the file. This reads the file two
//! or three times instead and holds only what the kept ways use, so a state's extract fits: first
//! (with a box) the nodes inside it, then the ways, then the places of the nodes those ways name.
//! Blocks are inflated and read on several threads, a batch at a time, and put together in the
//! file's order, so the result doesn't depend on the threads.
//!
//! Who may use a way follows the OSM wiki's access tags and its default access restrictions: a tag
//! for the mode (`foot=no`) beats `access`, which beats the highway class's default.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

use rustgis_geom::{Coord, Extent};

use super::{MAX_BLOB, Pb, Wire, bad, packed, zigzag};
use crate::{DataError, Result};

/// The most node references the kept ways may hold, about 24 bytes each while reading: past a
/// large state's walkable ways many times over.
const MAX_STREET_REFS: usize = if cfg!(target_arch = "wasm32") { 12_000_000 } else { 400_000_000 };
/// Bytes of compressed blocks read at a time, between looks at Cancel.
const BATCH_BYTES: usize = 24 << 20;

/// A way of travelling, as a bit of [`StreetWay::forward`] and [`StreetWay::backward`].
pub const WALK: u8 = 1;
/// See [`WALK`].
pub const BIKE: u8 = 2;
/// See [`WALK`].
pub const DRIVE: u8 = 4;

/// One way of the network.
#[derive(Clone, Debug, PartialEq)]
pub struct StreetWay {
    pub id: i64,
    /// Its vertices: `count` places in [`Streets::refs`] from `first`.
    first: u32,
    count: u32,
    /// The value of its `highway` tag (`platform` for a platform with none), as an index of
    /// [`Streets::classes`].
    class: u16,
    /// Its name, as an index of [`Streets::names`]; `u32::MAX` for none.
    name: u32,
    /// Who may travel along it ([`WALK`], [`BIKE`], [`DRIVE`]) in its own direction, and against it.
    pub forward: u8,
    pub backward: u8,
    /// Who of those only when they start or end there: a private drive, not a way through.
    pub private: u8,
    /// How fast it may be driven, in km/h: its `maxspeed`, or its class's usual speed.
    pub drive_kmh: f32,
    /// Whether that speed is its own `maxspeed`.
    pub speed_tagged: bool,
    /// A flight of steps.
    pub steps: bool,
    /// The outline of an area to walk on (a square), not a line along it.
    pub area: bool,
}

/// What was left out, and why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreetsSkipped {
    /// Vertices whose node the extract doesn't hold (ways cut at its edge).
    pub missing_nodes: u64,
    /// Ways left with fewer than two vertices.
    pub short_ways: u64,
    /// Roads and paths closed to every mode asked for.
    pub closed_ways: u64,
    /// `maxspeed` values not understood; the class's usual speed was used.
    pub unread_speeds: u64,
    /// Walkable squares, of which only the outline can be walked.
    pub areas: u64,
}

/// The streets read from an extract.
#[derive(Clone, Debug, Default)]
pub struct Streets {
    /// Each vertex's longitude and latitude, in 1e-7 degrees, in the order of their OSM ids.
    pub nodes: Vec<(i32, i32)>,
    /// How many times the kept ways pass each vertex, ends counted twice, up to 255: more than 1
    /// is a place where the network branches or stops ([`Streets::is_junction`]).
    uses: Vec<u8>,
    refs: Vec<u32>,
    pub ways: Vec<StreetWay>,
    classes: Vec<String>,
    names: Vec<String>,
    /// The vertices where walkers cross at traffic signals, in order.
    signals: Vec<u32>,
    pub skipped: StreetsSkipped,
}

impl Streets {
    /// The vertices of a way, as indexes of [`Streets::nodes`].
    pub fn refs(&self, way: &StreetWay) -> &[u32] {
        let first = way.first as usize;
        self.refs.get(first..first.saturating_add(way.count as usize)).unwrap_or(&[])
    }

    /// The place of a vertex.
    pub fn place(&self, node: u32) -> Option<Coord> {
        self.nodes.get(node as usize).map(|&(x, y)| Coord::new(f64::from(x) * 1e-7, f64::from(y) * 1e-7))
    }

    /// Whether several ways meet at a vertex, or one ends there.
    pub fn is_junction(&self, node: u32) -> bool {
        self.uses.get(node as usize).is_some_and(|n| *n > 1)
    }

    /// Whether walkers wait at a vertex for traffic signals (`crossing=traffic_signals`).
    pub fn has_signals(&self, node: u32) -> bool {
        self.signals.binary_search(&node).is_ok()
    }

    pub fn class(&self, way: &StreetWay) -> &str {
        self.classes.get(way.class as usize).map_or("", String::as_str)
    }

    pub fn name(&self, way: &StreetWay) -> Option<&str> {
        self.names.get(way.name as usize).map(String::as_str)
    }

    /// Heap bytes held.
    pub fn bytes(&self) -> usize {
        self.nodes.capacity() * size_of::<(i32, i32)>()
            + self.uses.capacity()
            + (self.refs.capacity() + self.signals.capacity()) * size_of::<u32>()
            + self.ways.capacity() * size_of::<StreetWay>()
            + self.names.iter().chain(&self.classes).map(|s| s.capacity() + size_of::<String>()).sum::<usize>()
    }
}

/// The usual driving speed of a highway class, in km/h, where no `maxspeed` is given: round figures
/// for the United States, where OSM has no legal defaults to read.
fn usual_kmh(class: &str) -> f32 {
    match class {
        "motorway" => 105.0,
        "trunk" => 88.0,
        "motorway_link" | "primary" => 65.0,
        "trunk_link" | "secondary" => 56.0,
        "primary_link" | "tertiary" => 48.0,
        "secondary_link" | "tertiary_link" | "unclassified" | "residential" | "road" => 40.0,
        "living_street" | "service" | "track" => 16.0,
        _ => 0.0,
    }
}

/// The modes a highway class is open to where no tag says otherwise.
fn usual_modes(class: &str) -> u8 {
    match class {
        "motorway" | "motorway_link" => DRIVE,
        "trunk" | "trunk_link" | "primary" | "primary_link" | "secondary" | "secondary_link" | "tertiary" | "tertiary_link"
        | "unclassified" | "residential" | "road" | "living_street" | "service" | "track" => WALK | BIKE | DRIVE,
        "path" | "cycleway" | "bridleway" => WALK | BIKE,
        "footway" | "pedestrian" | "steps" | "corridor" | "platform" | "elevator" => WALK,
        // Being built, planned, raced on, or nothing that is used.
        _ => 0,
    }
}

/// Whether a way is open: to all, to those who start or end there, or to none.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    All,
    Private,
    Closed,
}

/// What an access value says; `None` for one that says nothing known.
fn opens(value: &str) -> Option<Open> {
    match value {
        "yes" | "designated" | "permissive" | "official" | "destination" | "customers" | "public" | "delivery" | "discouraged" => {
            Some(Open::All)
        }
        "private" | "permit" | "residents" | "employees" => Some(Open::Private),
        "no" | "use_sidepath" | "agricultural" | "forestry" | "military" | "emergency" => Some(Open::Closed),
        _ => None,
    }
}

/// A `maxspeed` in km/h: a number, or one in mph or knots.
fn read_speed(value: &str) -> Option<f32> {
    let value = value.trim();
    let digits = value.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(value.len());
    let (number, unit) = (value.get(..digits)?, value.get(digits..)?);
    let number = number.parse::<f32>().ok().filter(|v| *v > 0.0 && *v < 400.0)?;
    match unit.trim() {
        "" | "km/h" | "kmh" | "kph" => Some(number),
        "mph" => Some(number * 1.609_344),
        "knots" => Some(number * 1.852),
        _ => None,
    }
}

/// What a way's tags say of travelling along it.
struct Rules {
    class: String,
    forward: u8,
    backward: u8,
    private: u8,
    drive_kmh: f32,
    speed_tagged: bool,
    speed_unread: bool,
    steps: bool,
    area: bool,
}

/// Reads a way's tags, or `None` when it is no road, path or platform.
fn rules<'t>(tag: impl Fn(&str) -> Option<&'t str>) -> Option<Rules> {
    let class = match tag("highway") {
        Some(class) => class,
        None if tag("public_transport") == Some("platform") || tag("railway") == Some("platform") => "platform",
        None => return None,
    };
    let area = tag("area") == Some("yes");
    let usual = usual_modes(class);
    let general = tag("access").and_then(opens);
    let vehicles = tag("vehicle").and_then(opens).or(general);
    let motor = tag("motorcar").or_else(|| tag("motor_vehicle")).and_then(opens).or(vehicles);
    // `access=yes` on a footway doesn't open it to cars: only a mode's own tag widens a class.
    let built = usual != 0;
    let mode = |bit: u8, own: Option<Open>, inherited: Option<Open>| match own.filter(|_| built) {
        Some(own) => own,
        None if usual & bit == 0 => Open::Closed,
        None => inherited.unwrap_or(Open::All),
    };
    let modes = [
        (WALK, mode(WALK, tag("foot").and_then(opens), general)),
        (BIKE, mode(BIKE, tag("bicycle").and_then(opens), vehicles)),
        (DRIVE, mode(DRIVE, None, motor)),
    ];
    let bits = |which: fn(Open) -> bool| modes.iter().filter(|(_, o)| which(*o)).fold(0, |b, (bit, _)| b | bit);
    let private = bits(|o| o == Open::Private);
    let open = bits(|o| o != Open::Closed);
    let (foot, bike, drive) = (open & WALK, open & BIKE, open & DRIVE);
    // One-way rules are for vehicles; walkers follow only their own.
    let round = matches!(tag("junction"), Some("roundabout" | "circular"));
    let direction = |value: Option<&str>| match value {
        Some("yes" | "true" | "1") => Some(1),
        Some("-1" | "reverse") => Some(-1),
        Some("no" | "false" | "0") => Some(0),
        _ => None,
    };
    let vehicle_way = direction(tag("oneway")).unwrap_or(i32::from(round || class == "motorway"));
    let contraflow = tag("cycleway").is_some_and(|v| v.starts_with("opposite"));
    let bike_way = direction(tag("oneway:bicycle")).unwrap_or(if contraflow { 0 } else { vehicle_way });
    let foot_way = direction(tag("oneway:foot")).unwrap_or(0);
    let (mut forward, mut backward) = (0, 0);
    for (bit, way) in [(foot, foot_way), (bike, bike_way), (drive, vehicle_way)] {
        if way >= 0 {
            forward |= bit;
        }
        if way <= 0 {
            backward |= bit;
        }
    }
    let tagged = tag("maxspeed");
    let speed = tagged.and_then(read_speed);
    Some(Rules {
        class: class.to_string(),
        forward,
        backward,
        private,
        drive_kmh: speed.unwrap_or(usual_kmh(class)),
        speed_tagged: speed.is_some(),
        speed_unread: drive != 0 && tagged.is_some() && speed.is_none(),
        steps: class == "steps",
        area,
    })
}

/// A block's strings and entity groups, without copying them.
struct Block<'a> {
    strings: Vec<&'a [u8]>,
    groups: Vec<&'a [u8]>,
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

fn open(data: &[u8]) -> Result<Block<'_>> {
    let mut b = Block { strings: Vec::new(), groups: Vec::new(), granularity: 100, lat_offset: 0, lon_offset: 0 };
    let mut p = Pb::new(data);
    while let Some((f, v)) = p.next()? {
        match (f, v) {
            (1, Wire::Bytes(table)) => {
                let mut s = Pb::new(table);
                while let Some((f, v)) = s.next()? {
                    if let (1, Wire::Bytes(s)) = (f, v) {
                        b.strings.push(s);
                    }
                }
            }
            (2, Wire::Bytes(g)) => b.groups.push(g),
            (17, Wire::Varint(v)) => b.granularity = i64::try_from(v).unwrap_or(100).max(1),
            (19, Wire::Varint(v)) => b.lat_offset = v as i64,
            (20, Wire::Varint(v)) => b.lon_offset = v as i64,
            _ => {}
        }
    }
    Ok(b)
}

/// Calls `each` with the id, longitude and latitude (1e-7 degrees) of every node of a block, and
/// returns whether the block also holds ways or relations.
fn each_node(data: &[u8], mut each: impl FnMut(i64, i32, i32)) -> Result<bool> {
    let block = open(data)?;
    nodes_in(&block, &mut each)
}

/// The ids of a block's nodes where walkers cross at signals.
fn signals_in(block: &Block<'_>) -> Result<Vec<i64>> {
    let index = |s: &[u8]| block.strings.iter().position(|t| *t == s).map(|i| i as u64);
    let (Some(key), Some(value)) = (index(b"crossing"), index(b"traffic_signals")) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for g in &block.groups {
        let mut p = Pb::new(g);
        while let Some((f, v)) = p.next()? {
            let (1 | 2, Wire::Bytes(m)) = (f, v) else { continue };
            let (mut ids, mut keys, mut vals, mut id): (&[u8], &[u8], &[u8], i64) = (&[], &[], &[], 0);
            let mut d = Pb::new(m);
            while let Some((g, v)) = d.next()? {
                match (g, v) {
                    (1, Wire::Bytes(b)) => ids = b,
                    (1, Wire::Varint(v)) => id = zigzag(v),
                    (2 | 10, Wire::Bytes(b)) => keys = b,
                    (3, Wire::Bytes(b)) => vals = b,
                    _ => {}
                }
            }
            if f == 1 {
                if packed(keys)?.into_iter().zip(packed(vals)?).any(|kv| kv == (key, value)) {
                    out.push(id);
                }
                continue;
            }
            // Dense nodes: each one's keys and values in turn, ended by a zero.
            let (mut ids, mut tags) = (Pb::new(ids), Pb::new(keys));
            while let Some(step) = ids.varint() {
                id = id.wrapping_add(zigzag(step));
                while let Some(k) = tags.varint().filter(|k| *k != 0) {
                    if (k, tags.varint()) == (key, Some(value)) {
                        out.push(id);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn nodes_in(block: &Block<'_>, each: &mut impl FnMut(i64, i32, i32)) -> Result<bool> {
    let place = |offset: i64, v: i64| super::to_fixed(offset.saturating_add(block.granularity.saturating_mul(v)));
    let mut more = false;
    for g in &block.groups {
        let mut p = Pb::new(g);
        while let Some((f, v)) = p.next()? {
            match (f, v) {
                (1, Wire::Bytes(node)) => {
                    let (mut id, mut lat, mut lon) = (0, 0, 0);
                    let mut n = Pb::new(node);
                    while let Some((f, v)) = n.next()? {
                        match (f, v) {
                            (1, Wire::Varint(v)) => id = zigzag(v),
                            (8, Wire::Varint(v)) => lat = zigzag(v),
                            (9, Wire::Varint(v)) => lon = zigzag(v),
                            _ => {}
                        }
                    }
                    each(id, place(block.lon_offset, lon), place(block.lat_offset, lat));
                }
                (2, Wire::Bytes(dense)) => {
                    let (mut ids, mut lats, mut lons): (&[u8], &[u8], &[u8]) = (&[], &[], &[]);
                    let mut d = Pb::new(dense);
                    while let Some((f, v)) = d.next()? {
                        match (f, v) {
                            (1, Wire::Bytes(b)) => ids = b,
                            (8, Wire::Bytes(b)) => lats = b,
                            (9, Wire::Bytes(b)) => lons = b,
                            _ => {}
                        }
                    }
                    let (mut i, mut a, mut o) = (Pb::new(ids), Pb::new(lats), Pb::new(lons));
                    let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
                    while let Some(d) = i.varint() {
                        let (Some(la), Some(lo)) = (a.varint(), o.varint()) else { return Err(bad("nodes without places")) };
                        id = id.wrapping_add(zigzag(d));
                        lat = lat.wrapping_add(zigzag(la));
                        lon = lon.wrapping_add(zigzag(lo));
                        each(id, place(block.lon_offset, lon), place(block.lat_offset, lat));
                    }
                }
                _ => more = true,
            }
        }
    }
    Ok(more)
}

/// A way as read from its block: its rules, name and node ids.
struct RawWay {
    id: i64,
    rules: Rules,
    name: Option<String>,
    refs: Vec<i64>,
}

/// The ways of a block that are open to any of `modes`, those with none of `inside` left out, and
/// how many roads were closed to all of them.
fn ways_of(data: &[u8], modes: u8, inside: Option<&[i64]>) -> Result<(Vec<RawWay>, u64)> {
    let block = open(data)?;
    let mut out = Vec::new();
    let mut closed = 0;
    for g in &block.groups {
        let mut p = Pb::new(g);
        while let Some((f, v)) = p.next()? {
            let (3, Wire::Bytes(way)) = (f, v) else { continue };
            let (mut id, mut keys, mut vals, mut refs): (i64, &[u8], &[u8], &[u8]) = (0, &[], &[], &[]);
            let mut w = Pb::new(way);
            while let Some((f, v)) = w.next()? {
                match (f, v) {
                    (1, Wire::Varint(v)) => id = v as i64,
                    (2, Wire::Bytes(b)) => keys = b,
                    (3, Wire::Bytes(b)) => vals = b,
                    (8, Wire::Bytes(b)) => refs = b,
                    _ => {}
                }
            }
            let string = |i: u64| usize::try_from(i).ok().and_then(|i| block.strings.get(i)).and_then(|s| std::str::from_utf8(s).ok());
            let tags: Vec<(&str, &str)> =
                packed(keys)?.into_iter().zip(packed(vals)?).filter_map(|(k, v)| Some((string(k)?, string(v)?))).collect();
            let tag = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            let Some(rules) = rules(tag) else { continue };
            if (rules.forward | rules.backward) & modes == 0 {
                closed += 1;
                continue;
            }
            let refs = super::deltas(refs)?;
            if inside.is_some_and(|ids| !refs.iter().any(|r| ids.binary_search(r).is_ok())) {
                continue;
            }
            out.push(RawWay { id, name: tag("name").map(str::to_string), rules, refs });
        }
    }
    Ok((out, closed))
}

/// The compressed data blocks of a file, read in batches.
struct Blobs<'s, S> {
    source: &'s mut S,
    size: u64,
    at: u64,
    header: bool,
}

impl<'s, S: Read + Seek> Blobs<'s, S> {
    fn new(source: &'s mut S) -> Result<Self> {
        let size = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        Ok(Self { source, size, at: 0, header: false })
    }

    fn take(&mut self, len: usize) -> Result<Vec<u8>> {
        // A length past the file's end is refused before memory is set aside for it.
        if len as u64 > self.size.saturating_sub(self.at) {
            return Err(bad("a block past the end"));
        }
        let mut out = vec![0; len];
        self.source.read_exact(&mut out)?;
        self.at += len as u64;
        Ok(out)
    }

    /// Limit decoded results as well as compressed bytes. A small blob can contain
    /// thousands of ways. Queue several blocks per worker to balance uneven work.
    fn batch(&mut self) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        let mut held = 0;
        let limit = crate::threads::max().saturating_mul(8);
        while held < BATCH_BYTES && out.len() < limit && self.at < self.size {
            let len = self.take(4)?;
            let len = <[u8; 4]>::try_from(len.as_slice()).map(u32::from_be_bytes).map_err(|_| bad("a block length"))? as usize;
            if len > 64 * 1024 {
                return Err(bad("a block header too large"));
            }
            let header = self.take(len)?;
            let (mut kind, mut size) = (Vec::new(), 0);
            let mut h = Pb::new(&header);
            while let Some((f, v)) = h.next()? {
                match (f, v) {
                    (1, Wire::Bytes(b)) => kind = b.to_vec(),
                    (3, Wire::Varint(n)) => size = usize::try_from(n).map_err(|_| bad("a blob size"))?,
                    _ => {}
                }
            }
            // The format's own limit, compressed as well as not.
            if size > MAX_BLOB {
                return Err(bad("a block larger than the format allows"));
            }
            let blob = self.take(size)?;
            match kind.as_slice() {
                b"OSMHeader" => {
                    super::check_header(&super::inflate(&blob)?)?;
                    self.header = true;
                }
                b"OSMData" if self.header => {
                    held += size;
                    out.push(blob);
                }
                b"OSMData" => return Err(bad("no OSMHeader block")),
                _ => {}
            }
        }
        if out.is_empty() && !self.header {
            return Err(bad("no OSMHeader block"));
        }
        Ok(out)
    }
}

/// Runs `work` on every block of `source`, inflated, on several threads, and gives what it makes
/// to `land` in file order. Later passes can omit inflation of known irrelevant blocks.
fn pass<S: Read + Seek, T: Send>(
    source: &mut S,
    include: impl Fn(usize) -> bool,
    work: impl Fn(&[u8]) -> Result<T> + Sync,
    mut land: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    let mut blobs = Blobs::new(source)?;
    let mut index = 0usize;
    loop {
        crate::progress::check()?;
        let before = blobs.at;
        let mut batch = blobs.batch()?;
        if batch.is_empty() {
            return Ok(());
        }
        batch.retain(|_| {
            let take = include(index);
            index += 1;
            take
        });
        let made = on_threads(&batch, |blob| work(&super::inflate(blob)?))?;
        drop(batch);
        for m in made {
            land(m)?;
        }
        crate::progress::step(usize::try_from(blobs.at - before).unwrap_or(0))?;
    }
}

/// `work` on each item, on as many threads as the user allows, in the items' order. A thread the
/// system refuses leaves its items to the others.
fn on_threads<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> Result<R> + Sync) -> Result<Vec<R>> {
    let threads = crate::threads::for_items(items.len());
    if threads <= 1 {
        return items.iter().map(work).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let run = || {
        let mut made = Vec::new();
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(item) = items.get(i) else { return made };
            made.push((i, work(item)));
        }
    };
    let mut made = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, run).ok()).collect();
        let mut made = run();
        for other in others {
            match other.join() {
                Ok(more) => made.extend(more),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        made
    });
    made.sort_unstable_by_key(|(i, _)| *i);
    made.into_iter().map(|(_, r)| r).collect()
}

/// An index of a text, added if new.
fn intern(text: String, all: &mut Vec<String>, seen: &mut HashMap<String, u32>) -> u32 {
    if let Some(&i) = seen.get(&text) {
        return i;
    }
    let i = u32::try_from(all.len()).unwrap_or(u32::MAX);
    all.push(text.clone());
    seen.insert(text, i);
    i
}

/// A vertex whose node wasn't found.
const NOWHERE: (i32, i32) = (i32::MIN, i32::MIN);

/// The ways kept so far, their vertices still named by OSM id.
#[derive(Default)]
struct Collected {
    out: Streets,
    refs: Vec<i64>,
    class_ids: HashMap<String, u32>,
    name_ids: HashMap<String, u32>,
}

impl Collected {
    fn add(&mut self, ways: Vec<RawWay>, closed: u64, modes: u8) -> Result<()> {
        let out = &mut self.out;
        out.skipped.closed_ways += closed;
        for w in ways {
            if self.refs.len().saturating_add(w.refs.len()) > MAX_STREET_REFS {
                return Err(too_large());
            }
            out.skipped.unread_speeds += u64::from(w.rules.speed_unread);
            out.skipped.areas += u64::from(w.rules.area && w.rules.forward & WALK & modes != 0);
            let class = intern(w.rules.class, &mut out.classes, &mut self.class_ids);
            out.ways.push(StreetWay {
                id: w.id,
                first: u32::try_from(self.refs.len()).map_err(|_| too_large())?,
                count: u32::try_from(w.refs.len()).map_err(|_| too_large())?,
                class: u16::try_from(class).map_err(|_| bad("too many kinds of road"))?,
                name: w.name.map_or(u32::MAX, |n| intern(n, &mut out.names, &mut self.name_ids)),
                forward: w.rules.forward & modes,
                backward: w.rules.backward & modes,
                private: w.rules.private & modes,
                drive_kmh: w.rules.drive_kmh,
                speed_tagged: w.rules.speed_tagged,
                steps: w.rules.steps,
                area: w.rules.area,
            });
            self.refs.extend(w.refs);
        }
        Ok(())
    }

    /// The ids of the nodes the ways use, in order.
    fn node_ids(&mut self) -> Vec<i64> {
        // The ways have all been read. Their class and name indices are final.
        self.class_ids = HashMap::new();
        self.name_ids = HashMap::new();
        let mut ids = self.refs.clone();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The streets, given the places of the nodes `ids` ([`NOWHERE`] where there is none).
    fn placed(self, mut ids: Vec<i64>, mut places: Vec<(i32, i32)>, crossings: &[i64]) -> Result<Streets> {
        let Collected { mut out, refs: raw_refs, .. } = self;
        // Compact in lockstep. A binary search in the remaining ids now returns
        // the final vertex index directly, including after gaps in the extract.
        if places.contains(&NOWHERE) {
            let mut positions = places.iter();
            ids.retain(|_| positions.next().is_some_and(|p| *p != NOWHERE));
            places.retain(|p| *p != NOWHERE);
            places.shrink_to_fit();
        }
        out.nodes = places;
        out.signals = crossings.iter().filter_map(|id| ids.binary_search(id).ok().map(|i| i as u32)).collect();
        out.signals.sort_unstable();
        out.uses = vec![0; out.nodes.len()];
        out.refs.reserve_exact(raw_refs.len());
        let mut short = 0;
        let mut missing = 0;
        let mut checked = 0usize;
        let mut stopped = Ok(());
        let (refs, uses) = (&mut out.refs, &mut out.uses);
        out.ways.retain_mut(|way| {
            checked += 1;
            if checked.is_multiple_of(4096) && stopped.is_ok() {
                stopped = crate::progress::check();
            }
            let raw = raw_refs.get(way.first as usize..way.first as usize + way.count as usize).unwrap_or(&[]);
            let first = refs.len();
            for id in raw {
                match ids.binary_search(id).ok().map(|i| i as u32) {
                    // A vertex named twice running is one place.
                    Some(i) if refs.len() == first || refs.last() != Some(&i) => refs.push(i),
                    Some(_) => {}
                    None => missing += 1,
                }
            }
            if refs.len() < first + 2 {
                refs.truncate(first);
                short += 1;
                return false;
            }
            way.first = first as u32;
            way.count = (refs.len() - first) as u32;
            let own = refs.get(first..).unwrap_or(&[]);
            for (k, i) in own.iter().enumerate() {
                if let Some(n) = uses.get_mut(*i as usize) {
                    *n = n.saturating_add(if k == 0 || k + 1 == own.len() { 2 } else { 1 });
                }
            }
            true
        });
        stopped?;
        out.skipped.short_ways = short;
        out.skipped.missing_nodes = missing;
        out.refs.shrink_to_fit();
        Ok(out)
    }
}

/// Streets from nodes and tagged ways already at hand (a test's, or another source's), read by the
/// same rules as a file's.
pub fn streets_of(nodes: &[(i64, Coord)], ways: &[(i64, &[i64], &[(&str, &str)])], modes: u8) -> Result<Streets> {
    let mut found = Collected::default();
    for (id, refs, tags) in ways {
        let tag = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        let Some(rules) = rules(tag) else { continue };
        if (rules.forward | rules.backward) & modes == 0 {
            found.out.skipped.closed_ways += 1;
            continue;
        }
        found.add(vec![RawWay { id: *id, rules, name: tag("name").map(str::to_string), refs: refs.to_vec() }], 0, modes)?;
    }
    let ids = found.node_ids();
    let mut places = vec![NOWHERE; ids.len()];
    for (id, c) in nodes {
        if let Ok(at) = ids.binary_search(id)
            && let Some(p) = places.get_mut(at)
        {
            let fixed = |v: f64| super::to_fixed((v * 1e9).round() as i64);
            *p = (fixed(c.x), fixed(c.y));
        }
    }
    found.placed(ids, places, &[])
}

/// Reads the streets open to any of `modes` ([`WALK`], [`BIKE`], [`DRIVE`]) from a `.osm.pbf` file;
/// with `within`, only ways that have a vertex in that box (whole, so they may leave it).
pub fn read_streets<S: Read + Seek>(source: &mut S, modes: u8, within: Option<Extent>) -> Result<Streets> {
    let size = usize::try_from(source.seek(SeekFrom::End(0))?).unwrap_or(usize::MAX);
    crate::progress::begin(size.saturating_mul(if within.is_some() { 3 } else { 2 }));
    // The extent pass already reads every primitive group. Remember which
    // blocks to inflate on the way and coordinate passes. Mixed blocks need
    // both. Bound the index and fall back to decoding any unindexed tail.
    let mut kinds = Vec::new();
    let inside = match within {
        None => None,
        Some(e) => {
            if !(e.min_x <= e.max_x && e.min_y <= e.max_y) {
                return Err(DataError::Format("the area to read streets in is empty".into()));
            }
            let mut ids: Vec<i64> = Vec::new();
            pass(
                source,
                |_| true,
                |data| {
                    let mut ids = Vec::new();
                    let mut nodes = false;
                    let other = each_node(data, |id, x, y| {
                        nodes = true;
                        let (x, y) = (f64::from(x) * 1e-7, f64::from(y) * 1e-7);
                        if x >= e.min_x && x <= e.max_x && y >= e.min_y && y <= e.max_y {
                            ids.push(id);
                        }
                    })?;
                    Ok((ids, nodes, other))
                },
                |(found, nodes, other)| {
                    if kinds.len() < 1 << 20 {
                        kinds.push((nodes, other));
                    }
                    if ids.len().saturating_add(found.len()) > MAX_STREET_REFS {
                        return Err(too_large());
                    }
                    ids.extend(found);
                    Ok(())
                },
            )?;
            ids.sort_unstable();
            Some(ids)
        }
    };
    let mut found = Collected::default();
    pass(
        source,
        |i| kinds.get(i).is_none_or(|&(_, other)| other),
        |data| ways_of(data, modes, inside.as_deref()),
        |(ways, closed)| found.add(ways, closed, modes),
    )?;
    drop(inside);
    let ids = found.node_ids();
    let mut places = vec![NOWHERE; ids.len()];
    let mut crossings: Vec<i64> = Vec::new();
    pass(
        source,
        |i| kinds.get(i).is_none_or(|&(nodes, _)| nodes),
        |data| {
            let mut found = Vec::new();
            // Writers keep a block's nodes in order of id, so the next one asked for is near the last.
            let mut from = 0usize;
            let block = open(data)?;
            nodes_in(&block, &mut |id, x, y| {
                let near = ids.get(from..from.saturating_add(64).min(ids.len())).unwrap_or(&[]);
                let at = match near.binary_search(&id) {
                    Ok(i) => Some(from + i),
                    Err(i) if i > 0 && i < near.len() => None,
                    Err(_) => match ids.binary_search(&id) {
                        Ok(i) => Some(i),
                        Err(i) => {
                            from = i;
                            None
                        }
                    },
                };
                if let Some(at) = at {
                    from = at;
                    found.push((at, (x, y)));
                }
            })?;
            Ok((found, signals_in(&block)?))
        },
        |(found, signals)| {
            crossings.extend(signals);
            for (at, place) in found {
                if let Some(p) = places.get_mut(at) {
                    *p = place;
                }
            }
            Ok(())
        },
    )?;
    found.placed(ids, places, &crossings)
}

fn too_large() -> DataError {
    DataError::Format("the extract holds more streets than fit: read an area of it, or a smaller extract".into())
}

#[cfg(test)]
pub(crate) mod tests;
