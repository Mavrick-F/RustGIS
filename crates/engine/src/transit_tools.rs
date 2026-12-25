//! The adapter between the geoprocessing tools and the transit library (`rustgis-transit`): it
//! reads the files and layers a tool names, runs the library and makes layers of what comes back.
//! Everything about timetables and travel times is in the library, which knows nothing of tools.
//!
//! The tools join the others as a suite of their own ([`rustgis_analysis::register_external`]), so
//! taking them out is taking out this file and its registration. They read files by path, which the
//! browser doesn't have: there they aren't listed.

use std::sync::{Arc, Mutex};

use rustgis_analysis::{Inputs, Output, ParamKind as K, ParamSpec as P, ToolResult, ToolSpec, control};
use rustgis_data::loss::{LossCode, LossMessage};
use rustgis_data::osm::streets::{self, Streets};
use rustgis_data::{Dataset, Field, FieldType, Geometry, GeometryType, Value, progress};
use rustgis_geom::{Coord, Extent};
use rustgis_transit::access::{self, Departures};
use rustgis_transit::date::Date;
use rustgis_transit::gtfs::{Feed, parse_time};
use rustgis_transit::router::{NEVER, Network, Rules};
use rustgis_transit::timetable::Timetable;
use rustgis_transit::walk::{Link, Walk};
use serde_json::Value as Json;

/// The key the suite registers its tools under.
pub const SOURCE: &str = "transit";
/// A network of at most this many bytes is kept for the next run over the same files.
const KEEP_BYTES: usize = 512 << 20;
/// The largest GTFS zip read.
const MAX_FEED_BYTES: u64 = 1 << 30;
/// The most pairs a travel time table holds.
const MAX_PAIRS: usize = 10_000_000;
const TOOLBOX: &str = "Analysis › Network";

pub fn register() {
    rustgis_analysis::register_external(SOURCE, specs, run);
}

const fn p(name: &'static str, label: &'static str, kind: K, required: bool, default: &'static str, help: &'static str) -> P {
    P { name, label, kind, required, default, help }
}

const STREETS: P =
    p("streets", "OpenStreetMap Extract", K::Path, true, "", "An .osm.pbf file covering the area, such as a state's from Geofabrik.");
const TIMETABLE: P = p("timetable", "GTFS Timetable", K::Path, true, "", "The operator's GTFS feed, a .zip file.");
const DATE: P = p("date", "Date", K::Text, true, "", "The day to travel, such as 2025-02-18. It must lie within the timetable.");
const TIME: P = p("time", "Leave At", K::Text, false, "\"08:00\"", "The time of day to leave, in the timetable's time zone.");
const WALK_SPEED: P = p("walkSpeed", "Walking Speed (km/h)", K::Number, false, "4.8", "How fast people walk.");
const SLACK: P = p(
    "transferSlack",
    "Time to Change (min)",
    K::Number,
    false,
    "2",
    "Spare time needed between leaving one vehicle and boarding the next, walks aside.",
);
const WINDOW: P = p(
    "window",
    "Departures Over (min)",
    K::Number,
    false,
    "1",
    "Takes the median travel time of leaving every minute for this long, up to 360. 1 leaves once, at the time above.",
);
const OUTPUT: P = p("output", "Output Name", K::Text, false, "", "");

const STREETS_PARAMS: &[P] = &[
    STREETS,
    p("mode", "Travel By", K::Choice(&["Walking", "Cycling", "Driving"]), false, "\"Walking\"", ""),
    p("area", "Area", K::Layer, false, "", "Reads only the ways that enter this layer's extent. Empty reads the whole extract."),
    OUTPUT,
];
const ISOCHRONE_PARAMS: &[P] = &[
    STREETS,
    TIMETABLE,
    p("point", "Point", K::Text, true, "", "The place to leave from: longitude, latitude."),
    DATE,
    TIME,
    p("minutes", "Minutes", K::Text, false, "\"15, 30, 45\"", "Travel times, separated by commas, up to 180."),
    WALK_SPEED,
    SLACK,
    OUTPUT,
];
const TIMES_PARAMS: &[P] = &[
    STREETS,
    TIMETABLE,
    p("origins", "Origins", K::Layer, true, "", "Points, or polygons measured from a point inside each."),
    p("destinations", "Destinations", K::Layer, true, "", "Points, or polygons measured to a point inside each."),
    DATE,
    TIME,
    WINDOW,
    p("cutoff", "Cutoff (min)", K::Number, false, "120", "Leaves out pairs that take longer."),
    WALK_SPEED,
    SLACK,
    OUTPUT,
];
const ACCESS_PARAMS: &[P] = &[
    STREETS,
    TIMETABLE,
    p("origins", "Origins", K::Layer, true, "", "Points or polygons, such as block groups. The result copies them with the count added."),
    p("destinations", "Destinations", K::Layer, false, "", "The places to count. Leave empty to count jobs from the LODES files below."),
    p(
        "weightField",
        "Count Field",
        K::Text,
        false,
        "",
        "A field of the destinations to add up, such as jobs. Empty counts the destinations.",
    ),
    p(
        "workplaces",
        "LODES Workplaces",
        K::Path,
        false,
        "",
        "A state's workplace area characteristics from the Census Bureau, unzipped, such as tn_wac_S000_JT00_2022.csv.",
    ),
    p("crosswalk", "LODES Crosswalk", K::Path, false, "", "The same state's geography crosswalk, unzipped, such as tn_xwalk.csv."),
    DATE,
    TIME,
    WINDOW,
    p("minutes", "Within (min)", K::Number, false, "45", "The travel time to count within."),
    WALK_SPEED,
    SLACK,
    OUTPUT,
];

fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            id: "streetsFromOsm",
            name: "Streets From OpenStreetMap",
            toolbox: TOOLBOX,
            summary: "Makes a line layer to route on from an OpenStreetMap extract: the ways open to walking, cycling or driving, with their one-way direction and speed for Service Area and OD Cost Matrix.",
            params: STREETS_PARAMS,
            run: rustgis_analysis::external_placeholder,
        },
        ToolSpec {
            id: "transitIsochrone",
            name: "Transit Isochrones",
            toolbox: TOOLBOX,
            summary: "Draws the areas reached from a place by walking and transit within given travel times, leaving at a date and time.",
            params: ISOCHRONE_PARAMS,
            run: rustgis_analysis::external_placeholder,
        },
        ToolSpec {
            id: "transitTravelTimes",
            name: "Transit Travel Times",
            toolbox: TOOLBOX,
            summary: "Measures the door-to-door travel time by walking and transit from each origin to each destination.",
            params: TIMES_PARAMS,
            run: rustgis_analysis::external_placeholder,
        },
        ToolSpec {
            id: "transitAccess",
            name: "Transit Access",
            toolbox: TOOLBOX,
            summary: "Counts what can be reached from each place by walking and transit within a travel time, such as the jobs within 45 minutes of each block group.",
            params: ACCESS_PARAMS,
            run: rustgis_analysis::external_placeholder,
        },
    ]
}

fn text<'p>(p: &'p Json, key: &str) -> &'p str {
    p.get(key).and_then(Json::as_str).unwrap_or("").trim()
}

/// A number given as one or as text, `default` when there is none, within `range`.
fn number(p: &Json, key: &str, label: &str, default: f64, range: std::ops::RangeInclusive<f64>) -> Result<f64, String> {
    let given = match p.get(key) {
        None | Some(Json::Null) => return Ok(default),
        Some(Json::String(t)) if t.trim().is_empty() => return Ok(default),
        Some(Json::String(t)) => t.trim().parse().ok(),
        Some(v) => v.as_f64(),
    };
    given.filter(|v| range.contains(v)).ok_or_else(|| format!("{label} must be a number from {} to {}", range.start(), range.end()))
}

fn layer<'i>(inp: &'i dyn Inputs, p: &Json, key: &str) -> Result<&'i Dataset, String> {
    let name = text(p, key);
    inp.dataset(name).ok_or_else(|| format!("there is no layer '{name}' for {key}"))
}

fn run(spec: &ToolSpec, inp: &dyn Inputs, params: &Json) -> Result<ToolResult, String> {
    // The library counts its progress, and looks at Cancel, through the readers' probe.
    let _probe = control::install_progress(control::current());
    match spec.id {
        "streetsFromOsm" => streets_layer(inp, params),
        "transitIsochrone" => isochrone(params),
        "transitTravelTimes" => travel_times(inp, params),
        "transitAccess" => access_map(inp, params),
        other => Err(format!("no tool '{other}'")),
    }
}

fn open(path: &str, what: &str) -> Result<std::fs::File, String> {
    if path.is_empty() {
        return Err(format!("{what} is required"));
    }
    std::fs::File::open(path).map_err(|e| format!("{what} '{path}' can't be opened: {e}"))
}

fn read_text(p: &Json, key: &str, what: &str) -> Result<Vec<u8>, String> {
    let file = open(text(p, key), what)?;
    read_within(file, what, MAX_FEED_BYTES)
}

fn read_within(file: std::fs::File, what: &str, most: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut out = Vec::new();
    file.take(most + 1).read_to_end(&mut out).map_err(|e| format!("{what} can't be read: {e}"))?;
    if out.len() as u64 > most {
        return Err(format!("{what} is larger than {} MB", most >> 20));
    }
    Ok(out)
}

/// What the streets reader left out, to be said.
fn street_losses(s: &Streets, tool: &str) -> Vec<LossMessage> {
    let k = &s.skipped;
    let mut out = Vec::new();
    let mut say = |n: u64, code: LossCode, text: &str| {
        if n > 0 {
            out.push(LossMessage { code, text: format!("{tool}: {n} {text}") });
        }
    };
    say(k.missing_nodes, LossCode::DroppedGeometry, "vertices of streets lie outside the extract, and were left out");
    say(k.short_ways, LossCode::DroppedFeature, "street(s) lie outside the extract but for one vertex, and were left out");
    say(
        k.unread_speeds,
        LossCode::ApproximatedTravelTime,
        "street(s) have a speed limit that isn't understood, and were given their class's usual speed",
    );
    say(k.areas, LossCode::ApproximatedTravelTime, "square(s) and other areas can be walked only around their edge");
    out
}

fn streets_layer(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    const TOOL: &str = "Streets From OpenStreetMap";
    let path = text(p, "streets");
    let mode = match text(p, "mode") {
        "" | "Walking" => streets::WALK,
        "Cycling" => streets::BIKE,
        "Driving" => streets::DRIVE,
        other => return Err(format!("Travel By must be Walking, Cycling or Driving, not '{other}'")),
    };
    let within = match text(p, "area") {
        "" => None,
        _ => Some(layer(inp, p, "area")?.extent()).filter(|e| !e.is_empty()),
    };
    if within.is_none() && !text(p, "area").is_empty() {
        return Err("the Area layer has no features to read streets around".into());
    }
    let mut file = open(path, "OpenStreetMap Extract")?;
    let read = streets::read_streets(&mut file, mode, within).map_err(|e| format!("{TOOL}: {e}"))?;
    let name = std::path::Path::new(path).file_name().map_or("osm".into(), |n| n.to_string_lossy().replace(".osm.pbf", ""));
    let name = if text(p, "output").is_empty() { format!("{name} streets") } else { text(p, "output").to_string() };
    let field = |(name, ty)| Field::new(name, ty);
    let mut out = Dataset::new(
        name,
        GeometryType::Polyline,
        [
            ("osm_id", FieldType::Integer),
            ("name", FieldType::Text),
            ("highway", FieldType::Text),
            ("oneway", FieldType::Integer),
            ("speed_kmh", FieldType::Double),
        ]
        .map(field)
        .into(),
    );
    let speed = |w: &streets::StreetWay| match mode {
        streets::WALK => f64::from(Rules::default().pace.metres_per_second * 3.6) / if w.steps { 3.0 } else { 1.0 },
        streets::BIKE => 16.0,
        _ => f64::from(w.drive_kmh),
    };
    for w in &read.ways {
        progress::check().map_err(|e| e.to_string())?;
        let line: Vec<Coord> = read.refs(w).iter().filter_map(|n| read.place(*n)).collect();
        let way = i64::from(w.forward & mode != 0) - i64::from(w.backward & mode != 0);
        let name = read.name(w).map_or(Value::Null, |n| Value::Text(n.into()));
        let speed = (speed(w) * 10.0).round() / 10.0;
        let values = vec![Value::Int(w.id), name, Value::Text(read.class(w).into()), Value::Int(way), Value::Float(speed)];
        out.push(Some(Geometry::Line(vec![line])), values);
    }
    if out.features.is_empty() {
        return Err(format!("{TOOL}: the extract has no such streets there"));
    }
    let message = format!(
        "{TOOL}: {} way(s); {} closed to it were left out. For travel times, use Units: Minutes, Speed Field: speed_kmh, One-Way Field: oneway",
        out.features.len(),
        read.skipped.closed_ways
    );
    Ok(ToolResult { findings: None, losses: street_losses(&read, TOOL), output: Output::Layer(out), messages: vec![message] })
}

/// A network and what it was made from: the files, as they were, and the rules.
struct Kept {
    from: (String, String, Vec<Option<std::time::SystemTime>>, Vec<u64>),
    network: Arc<(Network, Vec<LossMessage>)>,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

/// The network of the files a tool names, by its walking speed and time to change; the last one
/// made is kept while the files don't change.
fn network(p: &Json) -> Result<Arc<(Network, Vec<LossMessage>)>, String> {
    let (streets_path, feed_path) = (text(p, "streets").to_string(), text(p, "timetable").to_string());
    let mut rules = Rules::default();
    rules.pace.metres_per_second = match p.get("walkSpeed") {
        None | Some(Json::Null) => rules.pace.metres_per_second,
        _ => (number(p, "walkSpeed", "Walking Speed", 4.8, 0.5..=30.0)? / 3.6) as f32,
    };
    rules.transfer_slack = (number(p, "transferSlack", "Time to Change", 2.0, 0.0..=60.0)? * 60.0) as i32;
    let mut file = open(&streets_path, "OpenStreetMap Extract")?;
    let feed_file = open(&feed_path, "GTFS Timetable")?;
    let about = |f: &std::fs::File| f.metadata().ok().map(|m| (m.modified().ok(), m.len())).unwrap_or_default();
    let (a, b) = (about(&file), about(&feed_file));
    let settings = [u64::from(rules.pace.metres_per_second.to_bits()), rules.transfer_slack as u64, a.1, b.1];
    let from = (streets_path, feed_path, vec![a.0, b.0], settings.to_vec());
    if let Some(kept) = KEPT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|k| k.from == from) {
        return Ok(kept.network.clone());
    }
    let feed = Feed::read_zip(&read_within(feed_file, "GTFS Timetable", MAX_FEED_BYTES)?).map_err(|e| e.to_string())?;
    // Only the streets around the stops: as far as anyone walks to one.
    let mut around = Extent::EMPTY;
    for t in &feed.trips {
        for c in feed.calls(t) {
            if let Some(s) = feed.stops.get(c.stop as usize) {
                around.expand(s.place);
            }
        }
    }
    let far = f64::from(rules.access as f32 * rules.pace.metres_per_second) / 111_000.0;
    let wide = far / around.min_y.abs().max(around.max_y.abs()).min(80.0).to_radians().cos();
    let around = Extent::new(around.min_x - wide, around.min_y - far, around.max_x + wide, around.max_y + far);
    let read = streets::read_streets(&mut file, streets::WALK, Some(around)).map_err(|e| e.to_string())?;
    let mut losses = street_losses(&read, "Streets");
    let walk = Walk::new(&read, 40).map_err(|e| e.to_string())?;
    drop(read);
    let network = Network::new(walk, feed, rules).map_err(|e| e.to_string())?;
    losses.extend(network.losses());
    let bytes = network.bytes();
    let network = Arc::new((network, losses));
    *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = (bytes <= KEEP_BYTES).then(|| Kept { from, network: network.clone() });
    Ok(network)
}

/// The day's trips and the departure, in seconds from its start.
fn day(p: &Json, net: &Network) -> Result<(Timetable, i32), String> {
    let given = text(p, "date");
    let date = Date::parse(given).ok_or_else(|| format!("Date must be a day such as 2025-02-18, not '{given}'"))?;
    let time = match text(p, "time") {
        "" => 8 * 3600,
        t => parse_time(t).filter(|t| *t < 86_400).ok_or_else(|| format!("Leave At must be a time of day such as 08:00, not '{t}'"))?,
    };
    if let Some((first, last)) = net.feed.span()
        && !(first..=last).contains(&date)
    {
        return Err(format!("the timetable runs from {first} to {last}; {date} is outside it"));
    }
    let timetable = Timetable::new(&net.feed, date).map_err(|e| e.to_string())?;
    Ok((timetable, net.feed.clocks().at(date, time)))
}

fn isochrone(p: &Json) -> Result<ToolResult, String> {
    const TOOL: &str = "Transit Isochrones";
    let bad = || "Point must be a longitude and a latitude, such as -90.05, 35.15".to_string();
    let at: Vec<f64> = text(p, "point").split(',').map(|v| v.trim().parse().map_err(|_| bad())).collect::<Result<_, _>>()?;
    let &[x, y] = at.as_slice() else { return Err(bad()) };
    let minutes = match text(p, "minutes") {
        "" => "15, 30, 45",
        t => t,
    };
    let mut minutes: Vec<f64> = minutes
        .split([',', ' ', ';'])
        .filter(|v| !v.is_empty())
        .map(|v| {
            v.parse::<f64>().ok().filter(|m| *m > 0.0 && *m <= 180.0).ok_or("Minutes must be numbers from 1 to 180, such as 15, 30, 45")
        })
        .collect::<Result<_, _>>()?;
    minutes.sort_by(f64::total_cmp);
    minutes.dedup();
    let most = minutes.last().copied().filter(|_| minutes.len() <= 32).ok_or("give 1 to 32 travel times")?;
    let net = network(p)?;
    let (net, losses) = &*net;
    let (timetable, depart) = day(p, net)?;
    let link = net.link(Coord::new(x, y)).ok_or("the point lies too far from any street in the extract")?;
    let surface = access::surface(net, &timetable, &link, depart, (most * 60.0) as i32, 40.0).map_err(|e| e.to_string())?;
    let name = if text(p, "output").is_empty() { "Transit isochrones" } else { text(p, "output") };
    let mut out = Dataset::new(name, GeometryType::Polygon, vec![Field::new("minutes", FieldType::Double)]);
    // The largest first, so the others draw over it.
    for m in minutes.iter().rev() {
        let area = surface.within(m * 60.0).map_err(|e| e.to_string())?;
        if !area.is_empty() {
            out.push(Some(Geometry::Polygon(area)), vec![Value::Float(*m)]);
        }
    }
    let message = format!("{TOOL}: {} trips run on {}; drawn on a {:.0} m grid", timetable.running, timetable.date, surface.cell_m());
    Ok(ToolResult { findings: None, losses: losses.clone(), output: Output::Layer(out), messages: vec![message] })
}

/// Where a feature is measured from: its point, or one inside it.
fn place_of(g: &Geometry) -> Option<Coord> {
    match g {
        Geometry::Point(c) => Some(*c),
        other => rustgis_analysis::point_inside(other),
    }
}

/// The rows of a layer (its selection, when it has one), each on its nearest street, and a loss for
/// those that can't be.
fn places(
    inp: &dyn Inputs,
    p: &Json,
    key: &str,
    net: &Network,
    losses: &mut Vec<LossMessage>,
) -> Result<Vec<(usize, Option<Link>)>, String> {
    let ds = layer(inp, p, key)?;
    let chosen = inp.selection(text(p, key));
    let rows: Vec<usize> = if chosen.is_empty() { (0..ds.features.len()).collect() } else { chosen.to_vec() };
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        progress::check().map_err(|e| e.to_string())?;
        out.push((r, ds.features.geometry(r).and_then(place_of).and_then(|c| net.link(c))));
    }
    let off = out.iter().filter(|(_, l)| l.is_none()).count();
    if off == out.len() {
        return Err(format!("none of the features of '{}' lies near a street in the extract", ds.name));
    }
    if off > 0 {
        let text = format!("{off} feature(s) of '{}' lie more than {} m from any street, and can't be reached", ds.name, net.rules.snap_m);
        losses.push(LossMessage { code: LossCode::DroppedFeature, text });
    }
    Ok(out)
}

fn departures(p: &Json, depart: i32) -> Result<Departures, String> {
    Ok(Departures::window(depart, number(p, "window", "Departures Over", 1.0, 1.0..=360.0)? as usize, 0.5))
}

fn travel_times(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    const TOOL: &str = "Transit Travel Times";
    let cutoff = number(p, "cutoff", "Cutoff", 120.0, 1.0..=1440.0)?;
    let net = network(p)?;
    let (net, losses) = &*net;
    let mut losses = losses.clone();
    let (timetable, depart) = day(p, net)?;
    let (from, to) = (places(inp, p, "origins", net, &mut losses)?, places(inp, p, "destinations", net, &mut losses)?);
    if from.len().saturating_mul(to.len()) > MAX_PAIRS {
        return Err(format!("{TOOL}: {} by {} places are more than {MAX_PAIRS} pairs; select fewer", from.len(), to.len()));
    }
    let links = |v: &[(usize, Option<Link>)]| v.iter().map(|(_, l)| *l).collect::<Vec<_>>();
    let found =
        access::from_each(net, &timetable, &links(&from), &links(&to), &departures(p, depart)?, (cutoff * 60.0) as i32, |_, times| {
            times.iter().enumerate().filter(|(_, t)| **t != NEVER).map(|(i, t)| (i as u32, *t)).collect::<Vec<_>>()
        })
        .map_err(|e| e.to_string())?;
    let (origins, destinations) = (layer(inp, p, "origins")?, layer(inp, p, "destinations")?);
    let id = |ds: &Dataset, row: usize| ds.features.row(row).map_or(Value::Null, |f| Value::Int(f.id().cast_signed()));
    let name = if text(p, "output").is_empty() { "Transit travel times" } else { text(p, "output") };
    let fields = [("origin_fid", FieldType::Integer), ("destination_fid", FieldType::Integer), ("minutes", FieldType::Double)];
    let mut out = Dataset::new(name, GeometryType::None, fields.map(|(n, t)| Field::new(n, t)).into());
    for ((row, _), times) in from.iter().zip(&found) {
        progress::check().map_err(|e| e.to_string())?;
        for &(i, t) in times {
            let to = to.get(i as usize).map_or(Value::Null, |(r, _)| id(destinations, *r));
            out.push(None, vec![id(origins, *row), to, Value::Float((f64::from(t) / 6.0).round() / 10.0)]);
        }
    }
    let missed = from.len() * to.len() - out.features.len();
    let mut messages = vec![format!("{TOOL}: {} pair(s) on {}", out.features.len(), timetable.date)];
    if missed > 0 {
        messages.push(format!("{TOOL}: {missed} pair(s) take more than {cutoff} minutes or can't be travelled, and have no row"));
    }
    Ok(ToolResult { findings: None, losses, output: Output::Table(out), messages })
}

fn access_map(inp: &dyn Inputs, p: &Json) -> Result<ToolResult, String> {
    const TOOL: &str = "Transit Access";
    let minutes = number(p, "minutes", "Within", 45.0, 1.0..=360.0)?;
    let net = network(p)?;
    let (net, losses) = &*net;
    let mut losses = losses.clone();
    let (timetable, depart) = day(p, net)?;
    let from = places(inp, p, "origins", net, &mut losses)?;
    let (to, weights): (Vec<Option<Link>>, Vec<f64>) = if text(p, "destinations").is_empty() {
        let read = |key, what| read_text(p, key, what);
        let jobs = rustgis_transit::lodes::read(&read("workplaces", "LODES Workplaces")?, &read("crosswalk", "LODES Crosswalk")?, &[])
            .map_err(|e| e.to_string())?;
        if jobs.unplaced + jobs.unread > 0 {
            let text =
                format!("LODES: {} block(s) with no place and {} row(s) that can't be read were left out", jobs.unplaced, jobs.unread);
            losses.push(LossMessage { code: LossCode::DroppedFeature, text });
        }
        // A state's jobs beyond the network are out of reach, not lost: they aren't linked or said.
        let here = net.walk.extent();
        jobs.blocks.iter().filter(|b| here.contains(b.place)).map(|b| (net.link(b.place), b.jobs)).unzip()
    } else {
        let ds = layer(inp, p, "destinations")?;
        let field = match text(p, "weightField") {
            "" => None,
            name => Some(ds.field_index(name).ok_or_else(|| format!("'{}' has no field named '{name}'", ds.name))?),
        };
        let found = places(inp, p, "destinations", net, &mut losses)?;
        let empty = found.iter().filter(|(r, _)| field.is_some_and(|f| ds.value(*r, f).as_f64().is_none())).count();
        if empty > 0 {
            let text = format!("{empty} destination(s) of '{}' have no number in '{}', and count as 0", ds.name, text(p, "weightField"));
            losses.push(LossMessage { code: LossCode::DroppedValue, text });
        }
        found.into_iter().map(|(r, l)| (l, field.map_or(1.0, |f| ds.value(r, f).as_f64().filter(|v| v.is_finite()).unwrap_or(0.0)))).unzip()
    };
    let links: Vec<Option<Link>> = from.iter().map(|(_, l)| *l).collect();
    let cutoff = (minutes * 60.0) as i32;
    let sums = access::reachable(net, &timetable, &links, &to, &weights, &departures(p, depart)?, &[cutoff]).map_err(|e| e.to_string())?;
    let origins = layer(inp, p, "origins")?;
    let name = if text(p, "output").is_empty() { format!("{} access", origins.name) } else { text(p, "output").to_string() };
    let mut fields = origins.fields.clone();
    let mut reached = "reached".to_string();
    while fields.iter().any(|f| f.name.eq_ignore_ascii_case(&reached)) {
        reached.push('_');
    }
    fields.push(Field::new(reached, FieldType::Double));
    let mut out = Dataset::new(name, origins.geometry_type, fields);
    let mut largest = 0f64;
    for ((row, link), sum) in from.iter().zip(&sums) {
        progress::check().map_err(|e| e.to_string())?;
        let Some(f) = origins.features.row(*row) else { continue };
        let mut values: Vec<Value> = (0..origins.fields.len()).map(|i| f.value(i).to_value()).collect();
        let sum = sum.first().copied().unwrap_or(0.0);
        largest = largest.max(sum);
        values.push(if link.is_some() { Value::Float(sum) } else { Value::Null });
        out.push(f.geometry().cloned(), values);
    }
    let total: f64 = weights.iter().sum();
    let message = format!("{TOOL}: up to {largest} of {total} reached within {minutes} minutes on {}", timetable.date);
    Ok(ToolResult { findings: None, losses, output: Output::Layer(out), messages: vec![message] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;
    use serde_json::json;

    /// A folder with a small extract and feed, removed with it. The extract is a street grid 1 km
    /// a side around 35° N, 90° W; one route crosses it every ten minutes.
    struct Files(std::path::PathBuf);
    impl Drop for Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Files {
        fn new(name: &str) -> Files {
            let dir = std::env::temp_dir().join(format!("rustgis-transit-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("town.osm.pbf"), town()).unwrap();
            let mut times = String::from("trip_id,arrival_time,departure_time,stop_id,stop_sequence\n");
            let mut trips = String::from("route_id,service_id,trip_id\n");
            for k in 0..18 {
                trips += &format!("R,W,t{k}\n");
                let (h, m) = (7 + k / 6, k % 6 * 10);
                times += &format!("t{k},{h}:{m:02}:00,{h}:{m:02}:00,A,1\nt{k},{h}:{:02}:00,{h}:{:02}:00,B,2\n", m + 4, m + 4);
            }
            let tables: Vec<(String, Vec<u8>)> = [
                ("agency.txt", "agency_name,agency_timezone\nTown,America/Chicago\n"),
                ("stops.txt", "stop_id,stop_name,stop_lat,stop_lon\nA,West,35.0,-90.0\nB,East,35.0,-89.96\n"),
                ("routes.txt", "route_id,route_short_name,route_type\nR,1,3\n"),
                ("calendar.txt", "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nW,1,1,1,1,1,0,0,20250201,20250331\n"),
                ("trips.txt", &trips),
                ("stop_times.txt", &times),
            ]
            .map(|(n, t)| (n.to_string(), t.as_bytes().to_vec()))
            .into();
            std::fs::write(dir.join("feed.zip"), rustgis_data::zip::write(&tables).unwrap()).unwrap();
            Files(dir)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).display().to_string()
        }
        fn params(&self, more: Json) -> Json {
            let mut p = json!({"streets": self.path("town.osm.pbf"), "timetable": self.path("feed.zip"), "date": "2025-02-18"});
            for (k, v) in more.as_object().unwrap() {
                p[k] = v.clone();
            }
            p
        }
    }

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v > 127 {
            out.push(v as u8 | 128);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn field(n: u64, b: &[u8], out: &mut Vec<u8>) {
        varint(n << 3 | 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }
    fn deltas(v: &[i64]) -> Vec<u8> {
        let (mut out, mut last) = (Vec::new(), 0);
        for &x in v {
            let d = x - last;
            varint(((d << 1) ^ (d >> 63)) as u64, &mut out);
            last = x;
        }
        out
    }

    /// Five streets each way, about 910 by 1,110 m apart, the first one-way for vehicles.
    fn town() -> Vec<u8> {
        let mut out = Vec::new();
        let mut blob = |kind: &str, data: &[u8]| {
            let (mut b, mut h) = (Vec::new(), Vec::new());
            field(1, data, &mut b);
            field(1, kind.as_bytes(), &mut h);
            varint(3 << 3, &mut h);
            varint(b.len() as u64, &mut h);
            out.extend_from_slice(&(h.len() as u32).to_be_bytes());
            out.extend_from_slice(&h);
            out.extend_from_slice(&b);
        };
        let mut header = Vec::new();
        field(4, b"OsmSchema-V0.6", &mut header);
        field(4, b"DenseNodes", &mut header);
        blob("OSMHeader", &header);
        let nodes: Vec<(i64, i64, i64)> = (0..25).map(|i| (i + 1, -900_000_000 + i % 5 * 100_000, 350_000_000 + i / 5 * 100_000)).collect();
        let column = |f: fn(&(i64, i64, i64)) -> i64| deltas(&nodes.iter().map(f).collect::<Vec<_>>());
        let mut dense = Vec::new();
        field(1, &column(|n| n.0), &mut dense);
        field(8, &column(|n| n.2), &mut dense);
        field(9, &column(|n| n.1), &mut dense);
        let mut table = Vec::new();
        for s in ["", "highway", "residential", "oneway", "yes"] {
            field(1, s.as_bytes(), &mut table);
        }
        let (mut group, mut ways) = (Vec::new(), Vec::new());
        field(2, &dense, &mut group);
        for k in 0..10i64 {
            let refs: Vec<i64> = (0..5).map(|j| if k < 5 { k * 5 + j + 1 } else { j * 5 + k - 4 }).collect();
            let mut w = Vec::new();
            varint(1 << 3, &mut w);
            varint(100 + k as u64, &mut w);
            let one = k == 0;
            field(2, if one { &[1, 3] } else { &[1] }, &mut w);
            field(3, if one { &[2, 4] } else { &[2] }, &mut w);
            field(8, &deltas(&refs), &mut w);
            field(3, &w, &mut ways);
        }
        for g in [group, ways] {
            let mut block = Vec::new();
            field(1, &table, &mut block);
            field(2, &g, &mut block);
            blob("OSMData", &block);
        }
        out
    }

    fn points(name: &str, at: &[(f64, f64)]) -> Dataset {
        let mut ds = Dataset::new(name, GeometryType::Point, vec![Field::new("jobs", FieldType::Integer)]);
        for (i, &(x, y)) in at.iter().enumerate() {
            ds.push(Some(Geometry::Point(Coord::new(x, y))), vec![Value::Int(10 * (i as i64 + 1))]);
        }
        ds
    }

    fn session(layers: Vec<Dataset>) -> Session {
        let mut s = Session::new(crate::Project::default());
        for ds in layers {
            s.map_mut().add_dataset(ds);
        }
        s
    }

    fn made(s: &Session, name: &str) -> Dataset {
        let layer = s.map().layers.iter().find(|l| l.name == name).unwrap_or_else(|| panic!("no layer '{name}'"));
        layer.dataset.clone()
    }

    #[test]
    fn streets_from_an_extract_are_routed_by_the_network_tools() {
        let files = Files::new("streets");
        let mut s = session(vec![points("ends", &[(-90.0, 35.0), (-89.96, 35.0)])]);
        let run = |s: &mut Session, tool: &str, params: Json| s.run("gp.run", &json!({"tool": tool, "params": params}));
        run(&mut s, "streetsFromOsm", json!({"streets": files.path("town.osm.pbf"), "mode": "Driving", "output": "roads"})).unwrap();
        let roads = made(&s, "roads");
        assert_eq!(roads.features.len(), 10);
        let one = roads.field_index("oneway").unwrap();
        assert_eq!((0..10).filter(|r| roads.value(*r, one).as_f64() == Some(1.0)).count(), 1);
        run(
            &mut s,
            "serviceArea",
            json!({"network": "roads", "point": "-90.0, 35.0", "breaks": "2, 4", "units": "Minutes", "speedField": "speed_kmh", "onewayField": "oneway", "outputType": "Polygons", "output": "drive"}),
        )
        .unwrap();
        let areas = made(&s, "drive");
        assert_eq!((areas.features.len(), areas.geometry_type), (2, GeometryType::Polygon));
        assert!(run(&mut s, "streetsFromOsm", json!({"streets": files.path("none.osm.pbf")})).is_err());
        assert!(run(&mut s, "streetsFromOsm", json!({"streets": files.path("feed.zip")})).is_err());
    }

    #[test]
    fn transit_tools_ride_the_timetable() {
        let files = Files::new("ride");
        let mut s = session(vec![points("homes", &[(-90.0, 35.0), (-89.96, 35.04)]), points("work", &[(-89.96, 35.0), (-90.0, 35.02)])]);
        let run = |s: &mut Session, tool: &str, params: Json| s.run("gp.run", &json!({"tool": tool, "params": params}));
        run(
            &mut s,
            "transitTravelTimes",
            files.params(json!({"origins": "homes", "destinations": "work", "time": "08:06", "output": "times"})),
        )
        .unwrap();
        let table = s.project.tables.iter().find(|t| t.dataset.name == "times").expect("a table").dataset.clone();
        // Four minutes' wait and four aboard; on foot the 3.6 km take 45.
        assert_eq!(table.value(0, 2).as_f64(), Some(8.0));
        assert_eq!(table.features.len(), 4);
        run(&mut s, "transitIsochrone", files.params(json!({"point": "-90.0, 35.0", "minutes": "10, 20", "output": "reach"}))).unwrap();
        assert_eq!(made(&s, "reach").features.len(), 2);
        run(&mut s, "transitAccess", files.params(json!({"origins": "homes", "destinations": "work", "weightField": "jobs", "time": "08:06", "minutes": 10, "output": "count"}))).unwrap();
        let count = made(&s, "count");
        assert_eq!((count.value(0, 1).as_f64(), count.value(1, 1).as_f64()), (Some(10.0), Some(0.0)));
        // Jobs from the Census Bureau's files.
        std::fs::write(files.path("wac.csv"), "w_geocode,C000\n471570001001000,12\n471570001001001,5\n").unwrap();
        std::fs::write(files.path("xwalk.csv"), "tabblk2020,blklatdd,blklondd\n471570001001000,35.0,-89.96\n471570001001001,35.03,-90.0\n")
            .unwrap();
        let lodes = json!({"origins": "homes", "workplaces": files.path("wac.csv"), "crosswalk": files.path("xwalk.csv"), "time": "08:06", "minutes": 10, "output": "jobs"});
        run(&mut s, "transitAccess", files.params(lodes)).unwrap();
        assert_eq!(made(&s, "jobs").value(0, 1).as_f64(), Some(12.0));
        for (tool, bad) in [
            ("transitIsochrone", json!({"point": "-90.0, 35.0", "date": "2025-06-01"})),
            ("transitIsochrone", json!({"point": "-90.0, 35.0", "date": "soon"})),
            ("transitIsochrone", json!({"point": "-90.0"})),
            ("transitIsochrone", json!({"point": "0, 0"})),
            ("transitIsochrone", json!({"point": "-90.0, 35.0", "minutes": "0"})),
            ("transitIsochrone", json!({"point": "-90.0, 35.0", "time": "25:00"})),
            ("transitIsochrone", json!({"point": "-90.0, 35.0", "walkSpeed": 0})),
            ("transitTravelTimes", json!({"origins": "homes", "destinations": "nowhere"})),
            ("transitAccess", json!({"origins": "homes"})),
        ] {
            assert!(run(&mut s, tool, files.params(bad.clone())).is_err(), "{tool} {bad}");
        }
    }

    #[test]
    fn a_run_can_be_cancelled() {
        let files = Files::new("cancel");
        let mut s = session(Vec::new());
        // Stopped at its first looks, while it reads, builds and searches.
        for look in 1..20 {
            let run = crate::cmd::gp::tool_start(&mut s, "transitIsochrone", &files.params(json!({"point": "-90.0, 35.0"}))).unwrap();
            let control = control::Control::cancelled_at_look(look);
            let done = run.run(&control);
            assert!(control.is_cancelled(), "look {look} was never made");
            assert!(done.result.is_err_and(|e| e.contains("cancelled")), "look {look}");
        }
    }
}
