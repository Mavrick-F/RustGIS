//! Measures the library on real data, for comparing it with other programs:
//!
//! ```sh
//! cargo run --release -p rustgis-transit --example measure -- \
//!     <extract.osm.pbf> <feed.zip> <west,south,east,north | all> <command> …
//! ```
//!
//! - `build`: what the network holds and how long it takes.
//! - `points <count> <seed> <out.csv>`: random places on land people walk on, at most 400 m from a street.
//! - `pairs <pairs.csv> <date> <HH:MM> <out.csv>`: a travel time for each row `lon1,lat1,lon2,lat2`.
//! - `regional <date> <HH:MM> <origins.csv> <places.csv> <minutes> <out.csv> [window]`: how many of the places each
//!   origin reaches, leaving every minute for `window` minutes (the median counts).
//! - `times <date> <HH:MM> <pairs.csv> <window> <out.csv>`: the median time of each pair over a window, up to two hours.
//! - `matrix <date> <HH:MM> <pairs.csv>`: times between the first 100 origins and first 100 destinations.
//! - `isochrone <lon> <lat> <date> <HH:MM>`: areas within 15, 30 and 45 minutes.

#![expect(clippy::unwrap_used, clippy::print_stdout, reason = "a measuring program run by hand, not part of the library")]

use std::fmt::Write as _;
use std::time::Instant;

use rustgis_data::osm::streets::{WALK, read_streets};
use rustgis_geom::{Coord, Extent};
use rustgis_transit::access::{self, Departures};
use rustgis_transit::date::Date;
use rustgis_transit::gtfs::{Feed, parse_time};
use rustgis_transit::router::{Leg, Network, Router, Rules, journey};
use rustgis_transit::timetable::Timetable;
use rustgis_transit::walk::{Search, Walk};

/// The most memory this process has held, in MB.
fn peak_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|l| l.starts_with("VmHWM")).unwrap_or("");
    line.split_whitespace().nth(1).and_then(|k| k.parse::<u64>().ok()).unwrap_or(0) / 1024
}

fn numbers(path: &str) -> Vec<Vec<f64>> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines().map(|l| l.split(',').filter_map(|v| v.parse().ok()).collect::<Vec<f64>>()).filter(|v| v.len() > 1).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).unwrap().as_str();
    let mut rules = Rules::default();
    let setting = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<f64>().ok());
    if let Some(v) = setting("WALK_SPEED") {
        rules.pace.metres_per_second = v as f32;
    }
    if let Some(v) = setting("STEPS") {
        rules.pace.steps = v as f32;
    }
    if let Some(v) = setting("SIGNALS") {
        rules.pace.signals = v as f32;
    }
    if let Some(v) = setting("TURNS") {
        rules.pace.turns = v as f32;
    }
    if let Some(v) = setting("OFF_STREET") {
        rules.pace.off_street = v as f32;
    }
    if let Some(v) = setting("TRANSFER_SLACK") {
        rules.transfer_slack = v as i32;
    }
    if let Some(v) = setting("BOARD_SLACK") {
        rules.board_slack = v as i32;
    }
    for (name, limit) in
        [("ACCESS", &mut rules.access), ("EGRESS", &mut rules.egress), ("TRANSFER", &mut rules.transfer), ("DIRECT", &mut rules.direct)]
    {
        if let Some(v) = setting(name) {
            *limit = (v * 60.0) as i32;
        }
    }
    if let Some(v) = setting("RIDES") {
        rules.rides = v as usize;
    }
    let t = Instant::now();
    let within = (arg(2) != "all").then(|| {
        let v: Vec<f64> = arg(2).split(',').map(|v| v.parse().unwrap()).collect();
        Extent::new(v[0], v[1], v[2], v[3])
    });
    let streets = read_streets(&mut std::fs::File::open(arg(0)).unwrap(), WALK, within).unwrap();
    let read = t.elapsed();
    eprintln!(
        "streets: {} ways, {} vertices, {:?}, {read:.2?}, {} MB peak",
        streets.ways.len(),
        streets.nodes.len(),
        streets.skipped,
        peak_mb()
    );
    let t = Instant::now();
    let walk = Walk::new(&streets, 40).unwrap();
    drop(streets);
    eprintln!(
        "walk: {} junctions, {} stretches, {} dropped as islands, {} MB, {:.2?}, {} MB peak",
        walk.node_count(),
        walk.edge_count(),
        walk.islands,
        walk.bytes() >> 20,
        t.elapsed(),
        peak_mb()
    );
    let t = Instant::now();
    let feed = Feed::read_zip(&std::fs::read(arg(1)).unwrap()).unwrap();
    eprintln!("feed: {} stops, {} trips, {:?}, {:?}, {:.2?}", feed.stops.len(), feed.trips.len(), feed.span(), feed.skipped, t.elapsed());
    let t = Instant::now();
    let net = Network::new(walk, feed, rules).unwrap();
    eprintln!(
        "network: {} walks between stops, {} stops unlinked, {} MB, {:.2?}, {} MB peak",
        net.transfer_count(),
        net.unlinked,
        net.bytes() >> 20,
        t.elapsed(),
        peak_mb()
    );
    for l in net.losses() {
        eprintln!("  {}", l.text);
    }
    let day = |date: &str| {
        let t = Instant::now();
        let day = Timetable::new(&net.feed, Date::parse(date).unwrap()).unwrap();
        eprintln!("day {}: {} trips run, {} patterns, {:.2?}", day.date, day.running, day.pattern_count(), t.elapsed());
        day
    };
    let clock = |text: &str, date: &str| net.feed.clocks().at(Date::parse(date).unwrap(), parse_time(text).unwrap());
    match arg(3) {
        "build" => {}
        "points" => {
            let (count, mut state) = (arg(4).parse::<usize>().unwrap(), arg(5).parse::<u64>().unwrap());
            let e = within.unwrap_or_else(|| net.walk.extent());
            // SplitMix64.
            let mut random = || {
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                (z ^ (z >> 31)) as f64 / u64::MAX as f64
            };
            let (mut out, mut n) = (String::new(), 0);
            while n < count {
                let c = Coord::new(e.min_x + random() * e.width(), e.min_y + random() * e.height());
                if net.walk.link(c, 400.0).is_some() {
                    writeln!(out, "{:.6},{:.6}", c.x, c.y).unwrap();
                    n += 1;
                }
            }
            std::fs::write(arg(6), out).unwrap();
        }
        "pairs" => {
            let (day, depart) = (day(arg(5)), clock(arg(6), arg(5)));
            let rows = numbers(arg(4));
            let t = Instant::now();
            let next = std::sync::atomic::AtomicUsize::new(0);
            let made = std::sync::Mutex::new(vec![String::new(); rows.len()]);
            std::thread::scope(|scope| {
                for _ in 0..rustgis_data::threads::max() {
                    let _ = std::thread::Builder::new().spawn_scoped(scope, || {
                        let (mut router, mut egress) = (Router::new(&net, &day), Search::new(&net.walk));
                        while let Some((i, r)) = {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            rows.get(i).map(|r| (i, r))
                        } {
                            let links = (net.link(Coord::new(r[0], r[1])), net.link(Coord::new(r[2], r[3])));
                            let found = match links {
                                (Some(a), Some(b)) => journey(&mut router, &mut egress, &a, &b, depart, 8 * 3600).unwrap(),
                                _ => None,
                            };
                            let line = found.map_or("".into(), |j| {
                                let legs: Vec<String> = j
                                    .legs
                                    .iter()
                                    .map(|l| match l {
                                        Leg::Walk { start, end, .. } => format!("walk {}", end - start),
                                        Leg::Ride { trip, start, end, .. } => {
                                            let trip = &net.feed.trips[*trip as usize];
                                            format!("{} {start}-{end}", net.feed.routes[trip.route as usize].name)
                                        }
                                    })
                                    .collect();
                                format!("{},{},{}", j.seconds(), j.rides(), legs.join("; "))
                            });
                            made.lock().unwrap()[i] = line;
                        }
                    });
                }
            });
            let took = t.elapsed();
            let made = made.into_inner().unwrap();
            eprintln!("{} pairs, {} found, {took:.2?}, {} MB peak", rows.len(), made.iter().filter(|l| !l.is_empty()).count(), peak_mb());
            std::fs::write(arg(7), made.join("\n") + "\n").unwrap();
        }
        "regional" => {
            let (day, depart) = (day(arg(4)), clock(arg(5), arg(4)));
            let links = |path: &str| numbers(path).iter().map(|r| net.link(Coord::new(r[0], r[1]))).collect::<Vec<_>>();
            let (from, to) = (links(arg(6)), links(arg(7)));
            // A third column is what each place counts for, such as its jobs.
            let weights: Vec<f64> = numbers(arg(7)).iter().map(|r| r.get(2).copied().unwrap_or(1.0)).collect();
            let cutoff = arg(8).parse::<i32>().unwrap() * 60;
            let departures = Departures::window(depart, args.get(10).and_then(|m| m.parse().ok()).unwrap_or(1), 0.5);
            let t = Instant::now();
            let sums = access::reachable(&net, &day, &from, &to, &weights, &departures, &[cutoff]).unwrap();
            eprintln!(
                "regional: {} origins, {} places, {} departures, {} threads, mean {:.1}, {:.2?}, {} MB peak",
                from.len(),
                to.len(),
                departures.times.len(),
                rustgis_data::threads::max(),
                sums.iter().flatten().sum::<f64>() / from.len() as f64,
                t.elapsed(),
                peak_mb()
            );
            std::fs::write(arg(9), sums.iter().map(|s| format!("{}\n", s[0])).collect::<String>()).unwrap();
        }
        "times" => {
            let (day, depart) = (day(arg(4)), clock(arg(5), arg(4)));
            let rows = numbers(arg(6));
            let side = |k: usize| rows.iter().map(|r| net.link(Coord::new(r[k], r[k + 1]))).collect::<Vec<_>>();
            let departures = Departures::window(depart, arg(7).parse().unwrap(), 0.5);
            let lines = access::from_each(&net, &day, &side(0), &side(2), &departures, 2 * 3600, |i, t| {
                t.get(i).filter(|t| **t != rustgis_transit::router::NEVER).map_or(String::new(), |t| t.to_string())
            });
            std::fs::write(arg(8), lines.unwrap().join("\n") + "\n").unwrap();
        }
        "matrix" => {
            let (day, depart) = (day(arg(4)), clock(arg(5), arg(4)));
            let rows = numbers(arg(6));
            let side = |k: usize| rows.iter().take(100).map(|r| net.link(Coord::new(r[k], r[k + 1]))).collect::<Vec<_>>();
            let t = Instant::now();
            let found = access::from_each(&net, &day, &side(0), &side(2), &Departures::at(depart), 4 * 3600, |_, t| {
                t.iter().filter(|t| **t != rustgis_transit::router::NEVER).count()
            });
            eprintln!("matrix: 100 by 100, {} reached, {:.2?}, {} MB peak", found.unwrap().iter().sum::<usize>(), t.elapsed(), peak_mb());
        }
        "isochrone" => {
            let (day, depart) = (day(arg(6)), clock(arg(7), arg(6)));
            let at = net.link(Coord::new(arg(4).parse().unwrap(), arg(5).parse().unwrap())).unwrap();
            let t = Instant::now();
            let surface = access::surface(&net, &day, &at, depart, 45 * 60, 50.0).unwrap();
            for minutes in [15, 30, 45] {
                let area = surface.within(f64::from(minutes * 60)).unwrap();
                eprintln!("{minutes} min: {} polygons", area.len());
            }
            eprintln!("isochrone: {:?} nodes, {:.2?}, {} MB peak", surface.size(), t.elapsed(), peak_mb());
        }
        other => println!("no command '{other}'"),
    }
}
