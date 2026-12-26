//! GeoRSS: RSS 2.0, RSS 1.0 and Atom feeds whose items carry a place — GeoRSS Simple
//! (`georss:point`, `line`, `polygon`, `box`), GeoRSS GML (`georss:where` with a `gml:Point`,
//! `LineString`, `Polygon` or `Envelope`) or W3C Basic Geo (`geo:lat`/`geo:long`). Items become
//! points, lines and polygons layers with their title, link, description, date and id.
//!
//! The file is hostile: no DTD is read, the node count is capped, and items whose coordinates
//! can't be read are skipped and counted; unreadable polygon holes are omitted and counted.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use roxmltree::{Node, NodeId, ParsingOptions};
use rustgis_geom::Coord;

use crate::xml::{LeftOut, left_out_list};
use crate::{DataError, Dataset, Field, FieldType, Geometry, GeometryType, ReadReport, Result, Value};

/// GeoRSS file types (feeds are often plain `.xml`, which is read when its contents say so).
pub const EXTENSIONS: &[&str] = &["georss", "rss", "atom"];

/// Whether XML text looks like a feed with places in it.
pub fn looks_like_georss(text: &str) -> bool {
    let head = crate::io::cut(text, 8192);
    (head.contains("<rss") || head.contains("<feed") || head.contains("<rdf:RDF"))
        && (head.contains("georss") || head.contains("w3.org/2003/01/geo"))
}

fn local<'a>(n: &Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn child<'a, 'i>(n: &Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && local(c) == name)
}

fn text_of(n: &Node) -> String {
    n.descendants().filter(|t| t.is_text()).filter_map(|t| t.text()).collect::<String>().trim().to_string()
}

fn child_text(n: &Node, name: &str) -> Option<String> {
    let t = text_of(&child(n, name)?);
    (!t.is_empty()).then_some(t)
}

/// `lat lon lat lon …` (GeoRSS's order) as coordinates; `None` when any is out of range or the
/// count is odd.
fn lat_lons(s: &str) -> Option<Vec<Coord>> {
    let v: Vec<f64> =
        s.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()).map(|t| t.parse().ok()).collect::<Option<_>>()?;
    let (pairs, rest) = v.as_chunks::<2>();
    if pairs.is_empty() || !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|&[lat, lon]| ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then(|| Coord::new(lon, lat)))
        .collect()
}

fn ring(mut pts: Vec<Coord>) -> Option<Vec<Coord>> {
    if pts.first() != pts.last() {
        pts.push(*pts.first()?);
    }
    (pts.len() >= 4).then_some(pts)
}

fn bbox(ll: Coord, ur: Coord) -> Option<Geometry> {
    (ll.x < ur.x && ll.y < ur.y).then(|| Geometry::Polygon(vec![vec![vec![ll, Coord::new(ur.x, ll.y), ur, Coord::new(ll.x, ur.y), ll]]]))
}

/// An item's place, `Ok(None)` when it has none, `Err` when it has one that can't be read.
/// Unreadable polygon holes and coordinate pairs past the first in points are counted where omitted.
fn place(item: &Node, lost_holes: &mut usize, excess_points: &mut usize) -> std::result::Result<Option<Geometry>, ()> {
    let g = |name: &str| item.children().find(|c| c.is_element() && local(c) == name);
    let parse = |n: Node| lat_lons(&text_of(&n)).ok_or(());
    let mut point = |pts: Vec<Coord>| {
        *excess_points += pts.len().saturating_sub(1);
        pts.first().map(|c| Some(Geometry::Point(*c))).ok_or(())
    };
    if let Some(n) = g("point") {
        return point(parse(n)?);
    }
    if let Some(n) = g("line") {
        let pts = parse(n)?;
        return if pts.len() >= 2 { Ok(Some(Geometry::Line(vec![pts]))) } else { Err(()) };
    }
    if let Some(n) = g("polygon") {
        return ring(parse(n)?).map(|r| Some(Geometry::Polygon(vec![vec![r]]))).ok_or(());
    }
    if let Some(n) = g("box") {
        return match parse(n)?.as_slice() {
            [ll, ur] => bbox(*ll, *ur).map(Some).ok_or(()),
            _ => Err(()),
        };
    }
    if let Some(w) = g("where") {
        // GML inside: the first geometry element.
        let Some(gml) = w.descendants().find(|d| d.is_element() && matches!(local(d), "Point" | "LineString" | "Polygon" | "Envelope"))
        else {
            return Err(());
        };
        let pos = |name: &str| gml.descendants().find(|d| d.is_element() && local(d) == name).ok_or(());
        return match local(&gml) {
            "Point" => point(parse(pos("pos")?)?),
            "LineString" => {
                let pts = parse(pos("posList")?)?;
                if pts.len() >= 2 { Ok(Some(Geometry::Line(vec![pts]))) } else { Err(()) }
            }
            "Polygon" => {
                let ext = gml.descendants().find(|d| d.is_element() && local(d) == "exterior").ok_or(())?;
                let outer = ring(parse(ext.descendants().find(|d| d.is_element() && local(d) == "posList").ok_or(())?)?).ok_or(())?;
                let mut rings = vec![outer];
                for i in gml.descendants().filter(|d| d.is_element() && local(d) == "interior") {
                    if let Some(r) = i
                        .descendants()
                        .find(|d| d.is_element() && local(d) == "posList")
                        .and_then(|p| lat_lons(&text_of(&p)))
                        .and_then(ring)
                    {
                        rings.push(r);
                    } else {
                        *lost_holes += 1;
                    }
                }
                Ok(Some(Geometry::Polygon(vec![rings])))
            }
            _ => {
                let ll = parse(pos("lowerCorner")?)?;
                let ur = parse(pos("upperCorner")?)?;
                match (ll.first(), ur.first()) {
                    (Some(a), Some(b)) => bbox(*a, *b).map(Some).ok_or(()),
                    _ => Err(()),
                }
            }
        };
    }
    // W3C Basic Geo: geo:lat and geo:long, on the item or in a geo:Point.
    let holder = g("Point").unwrap_or(*item);
    match (child_text(&holder, "lat"), child_text(&holder, "long").or_else(|| child_text(&holder, "lon"))) {
        (Some(lat), Some(lon)) => point(lat_lons(&format!("{lat} {lon}")).ok_or(())?),
        (None, None) => Ok(None),
        _ => Err(()),
    }
}

const FIELDS: [&str; 6] = ["title", "link", "description", "date", "id", "category"];

/// The elements a field is read from, in the order they are preferred: RSS's and Atom's
/// spellings (`date` is Dublin Core's `dc:date`). [`pick`] chooses among them.
const TITLE: &[&str] = &["title"];
const DESCRIPTION: &[&str] = &["description", "summary", "content"];
const DATE: &[&str] = &["pubDate", "updated", "published", "date"];
const ID: &[&str] = &["guid", "id"];

/// Whether an element is Media RSS's. Its `media:title`, `media:description` and `media:content`
/// share local names with the item's own, which feeds write with no namespace (RSS 2.0) or with
/// RSS 1.0's, Atom's or Dublin Core's.
fn media(n: &Node) -> bool {
    n.tag_name().namespace().is_some_and(|ns| ns.starts_with("http://search.yahoo.com/mrss"))
}

/// An item's child elements of these names: its own in the order of the names, then Media RSS's,
/// which are read only when there is nothing else.
fn candidates<'s, 'a, 'i>(item: &'s Node<'a, 'i>, names: &'s [&'s str]) -> impl Iterator<Item = Node<'a, 'i>> + 's {
    [false, true].into_iter().flat_map(move |m| {
        names.iter().flat_map(move |&name| item.children().filter(move |c| c.is_element() && !nil(c) && local(c) == name && media(c) == m))
    })
}

/// A `link`'s address: Atom's `href`, or RSS's text. A blank one is no address.
fn link_of(l: &Node) -> Option<String> {
    if nil(l) {
        return None;
    }
    let href = l.attribute("href").map(str::trim).filter(|h| !h.is_empty());
    href.map(str::to_string).or_else(|| Some(bounded_text(l))).filter(|t| !t.is_empty())
}

/// A `category`'s name: Atom's `term`, or RSS's text.
fn category_of(c: &Node) -> Option<String> {
    if nil(c) {
        return None;
    }
    let term = c.attribute("term").map(str::trim).filter(|t| !t.is_empty());
    term.map(str::to_string).or_else(|| Some(bounded_text(c))).filter(|t| !t.is_empty())
}

/// The elements an item's fields are read from, and what each says.
struct Picked<'a, 'i> {
    title: Option<(Node<'a, 'i>, String)>,
    link: Option<(Node<'a, 'i>, String)>,
    description: Option<(Node<'a, 'i>, String)>,
    date: Option<(Node<'a, 'i>, String)>,
    id: Option<(Node<'a, 'i>, String)>,
    /// Every category with a name, in order.
    categories: Vec<(Node<'a, 'i>, String)>,
}

/// Picks, for each field, the first of its elements that has a value.
fn pick<'a, 'i>(item: &Node<'a, 'i>) -> Picked<'a, 'i> {
    let first = |names: &[&str]| candidates(item, names).find_map(|c| Some((c, Some(bounded_text(&c)).filter(|t| !t.is_empty())?)));
    // An Atom entry can list several links (`self`, `edit`, `enclosure`, `related`): its page is
    // the `alternate` one, then a link without `rel`, which means the same; any link otherwise.
    // Plain links always come before Media RSS links across all tiers.
    let valued = |l: &Node<'a, 'i>| Some((*l, link_of(l)?));
    let alternate = |l: &&Node| l.attribute("rel").is_some_and(|r| r.trim().eq_ignore_ascii_case("alternate"));
    let pick_link = |links: &[Node<'a, 'i>]| {
        links
            .iter()
            .filter(alternate)
            .find_map(valued)
            .or_else(|| links.iter().filter(|l| l.attribute("rel").is_none()).find_map(valued))
            .or_else(|| links.iter().find_map(valued))
    };
    let (plain_links, media_links): (Vec<Node>, Vec<Node>) = candidates(item, &["link"]).partition(|c| !media(c));
    let link = pick_link(&plain_links).or_else(|| pick_link(&media_links));
    Picked {
        title: first(TITLE),
        link,
        description: first(DESCRIPTION),
        date: first(DATE),
        id: first(ID),
        categories: item
            .children()
            .filter(|c| c.is_element() && !nil(c) && local(c) == "category")
            .filter_map(|c| Some((c, category_of(&c)?)))
            .collect(),
    }
}

/// An item's attributes, from the elements picked for them.
fn attrs(picked: &Picked) -> Vec<Value> {
    // Every category, in order and once each: an item filed under several keeps them all.
    // The set answers "seen before?" in one lookup, so an item with many categories stays linear.
    let mut seen: HashSet<&str> = HashSet::new();
    let categories: Vec<&str> = picked.categories.iter().map(|(_, t)| t.as_str()).filter(|t| seen.insert(t)).collect();
    let category = (!categories.is_empty()).then(|| categories.join("; "));
    [&picked.title, &picked.link, &picked.description, &picked.date, &picked.id]
        .into_iter()
        .map(|p| p.as_ref().map(|(_, v)| v.clone()))
        .chain([category])
        .map(|v| v.map(Value::Text).unwrap_or_default())
        .collect()
}

/// The child elements that give an item its place, by their names without a namespace, as
/// [`place`] looks them up. These lists must stay in step with it.
const PLACE_ELEMENTS: [&str; 9] = ["point", "line", "polygon", "box", "where", "Point", "lat", "long", "lon"];
/// The place elements [`place`] reads first, in its order, and those of W3C Basic Geo, a point,
/// which it reads when an item has none of the others: [`PLACE_ELEMENTS`] in two parts.
const FIRST_PLACES: [&str; 5] = ["point", "line", "polygon", "box", "where"];
const GEO_ELEMENTS: [&str; 4] = ["Point", "lat", "long", "lon"];

/// Whether text holds anything but spaces.
fn filled(text: &str) -> bool {
    !text.trim().is_empty()
}

/// Whether an element says it has no value: XML Schema's `xsi:nil`.
fn nil(n: &Node) -> bool {
    n.attribute((XSI, "nil")).is_some_and(|v| matches!(v.trim(), "true" | "1"))
}
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// Visits an element and the nodes inside it, in document order, until `visit` says stop, and
/// says whether it did. What is below an element marked as having no value (`xsi:nil`) is passed
/// over, and so is an item inside this one, which is read as a feature of its own: each node is
/// visited for one item only, however items nest. [`crate::xml::parse`] bounds the depth.
fn walk<'a, 'i>(n: Node<'a, 'i>, depth: usize, visit: &mut impl FnMut(Node<'a, 'i>) -> bool) -> bool {
    if depth > crate::xml::MAX_DEPTH || (n.is_element() && (nil(&n) || matches!(local(&n), "item" | "entry"))) {
        return false;
    }
    visit(n) || n.children().any(|c| walk(c, depth + 1, visit))
}

/// The text of an element, as [`walk`] reads it: a nil element and nested items add none.
fn bounded_text(n: &Node) -> String {
    let mut text = String::new();
    walk(*n, 0, &mut |d| {
        if d.is_text() {
            text.push_str(d.text().unwrap_or_default());
        }
        false
    });
    text.trim().to_string()
}

/// Whether an element holds anything: text, or an attribute's value (an `enclosure`'s address),
/// its own or of an element inside it. An empty element has nothing to leave out, and neither
/// has one that says it has no value, whatever else it carries.
fn holds_something(n: &Node) -> bool {
    let held = |a: roxmltree::Attribute| !(a.namespace() == Some(XSI) && a.name() == "nil") && filled(a.value());
    walk(*n, 0, &mut |d| if d.is_text() { d.text().is_some_and(filled) } else { d.attributes().any(held) })
}

/// The addresses (`url`, `href` or `src`) of an element and of the elements inside it.
fn addresses<'a>(n: &Node<'a, '_>) -> Vec<&'a str> {
    let mut found = Vec::new();
    walk(*n, 0, &mut |d| {
        found.extend(["url", "href", "src"].iter().filter_map(|a| d.attribute(*a)).map(str::trim).filter(|v| !v.is_empty()));
        false
    });
    found
}

/// Whether one of the addresses of `n` is not among the words of what was read from it.
fn has_unread_address(n: &Node, read: &str) -> bool {
    let found = addresses(n);
    if found.is_empty() {
        return false;
    }
    let words: HashSet<&str> = read.split_whitespace().collect();
    found.iter().any(|a| *a != read && !words.contains(a))
}

/// What is lost of an element of a field's kind, as the notice names it. One that was picked
/// loses text beside a category's `term` or the addresses inside it, such as the links of an
/// XHTML `summary`. Another loses what it holds, unless it is empty or says what was read for its
/// field.
fn field_loss<'a>(
    c: &Node<'a, '_>,
    picked: &Picked<'a, '_>,
    used: &HashMap<NodeId, &str>,
    categories: &HashSet<&str>,
) -> Option<Cow<'a, str>> {
    let name = local(c);
    let field = match name {
        "link" => &picked.link,
        "category" => &None,
        _ if TITLE.contains(&name) => &picked.title,
        _ if DESCRIPTION.contains(&name) => &picked.description,
        _ if DATE.contains(&name) => &picked.date,
        _ => &picked.id,
    };
    let inside = || Cow::Owned(format!("addresses inside {name}"));
    if let Some(&read) = used.get(&c.id()) {
        let text = bounded_text(c);
        if name == "category" && !text.is_empty() && !categories.contains(text.as_str()) {
            return Some(Cow::Borrowed(name));
        }
        if name == "link" && !text.is_empty() && text != read {
            return Some(Cow::Borrowed(name));
        }
        return has_unread_address(c, read).then(inside);
    }
    if nil(c) {
        return None;
    }
    let attribute = match name {
        "link" => c.attribute("href"),
        "category" => c.attribute("term"),
        _ => None,
    };
    let text = bounded_text(c);
    let value = attribute.map(str::trim).filter(|v| !v.is_empty()).unwrap_or(text.as_str());
    if value.is_empty() {
        return (!addresses(c).is_empty()).then_some(Cow::Borrowed(name));
    }
    let same = if name == "category" { categories.contains(value) } else { field.as_ref().is_some_and(|(_, v)| v == value) };
    if !same || (name == "link" && !text.is_empty() && text != value) {
        return Some(Cow::Borrowed(name));
    }
    has_unread_address(c, value).then(inside)
}

/// Counts, by name, what an item holds that isn't read, and so is left out: the child elements
/// that aren't read and hold something (`elev`, `author`, `enclosure` and the like), another
/// value of a field (see [`field_loss`]), a category's `label` of its own, and a second place of
/// another kind, such as a `polygon` beside the `point` that is read. A W3C point beside a
/// `point` is the same place given twice, which feeds do, and not a second one; neither is a
/// second element of the name that is read. An Atom entry is an item here too, as in the notices
/// beside this one.
fn count_left_out<'a>(item: &Node<'a, '_>, picked: &Picked<'a, '_>, left_out: &mut LeftOut) {
    // The place `place` reads, found once for the item: the first it has of `FIRST_PLACES`.
    let placed = FIRST_PLACES.into_iter().find(|n| item.children().any(|e| e.is_element() && local(&e) == *n));
    let used: HashMap<NodeId, &str> = [&picked.title, &picked.link, &picked.description, &picked.date, &picked.id]
        .into_iter()
        .flatten()
        .chain(&picked.categories)
        .map(|(n, v)| (n.id(), v.as_str()))
        .collect();
    let categories: HashSet<&str> = picked.categories.iter().map(|(_, t)| t.as_str()).collect();
    // Each name counts once for an item, so the count is of items. Keep the per-item set bounded
    // to the kinds `left_out` tracks so crafted feeds with many unique tags don't grow it.
    let mut seen: HashSet<Cow<'a, str>> = HashSet::new();
    let mut record = |name: Cow<'a, str>| {
        if seen.contains(&name) {
            return;
        }
        let tracked = left_out.tracks("item", &name) || !left_out.is_full();
        left_out.add("item", &name, 1);
        if tracked {
            seen.insert(name);
        }
    };
    for c in item.children().filter(Node::is_element) {
        let name = local(&c);
        // An item inside this one is read as a feature of its own.
        if matches!(name, "item" | "entry") {
            continue;
        }
        if PLACE_ELEMENTS.contains(&name) {
            let second = placed.is_some_and(|p| name != p && !(p == "point" && GEO_ELEMENTS.contains(&name)));
            if second && holds_something(&c) {
                record(Cow::Borrowed(name));
            }
        } else if name == "category" || name == "link" || [TITLE, DESCRIPTION, DATE, ID].iter().any(|f| f.contains(&name)) {
            if let Some(loss) = field_loss(&c, picked, &used, &categories) {
                record(loss);
            }
            let label = c.attribute("label").map(str::trim).filter(|l| !l.is_empty());
            if name == "category" && !nil(&c) && label.is_some_and(|l| !categories.contains(l)) {
                record(Cow::Borrowed("category label"));
            }
        } else if holds_something(&c) {
            record(Cow::Borrowed(name));
        }
    }
}

/// Reads a GeoRSS feed into its points, lines and polygons layers (those with items).
pub fn read(file_name: &str, bytes: &[u8]) -> Result<Vec<(Dataset, ReadReport)>> {
    let name = std::path::Path::new(file_name).file_stem().and_then(|s| s.to_str()).unwrap_or("feed").to_string();
    let text = std::str::from_utf8(bytes).map_err(|_| DataError::Format(format!("{file_name} is not UTF-8 text")))?;
    let opts = ParsingOptions { allow_dtd: false, nodes_limit: crate::io::XML_NODES, ..ParsingOptions::default() };
    let doc = crate::xml::parse(text.trim_start_matches('\u{feff}'), opts).map_err(|e| DataError::Format(format!("{file_name}: {e}")))?;
    let root = doc.root_element();
    if !matches!(local(&root), "rss" | "feed" | "RDF") {
        return Err(DataError::Format(format!("{file_name}: not an RSS or Atom feed")));
    }
    let fields = || FIELDS.iter().map(|f| Field::new(*f, FieldType::Text)).collect::<Vec<_>>();
    let mut layers = [
        Dataset::new(format!("{name} points"), GeometryType::Point, fields()),
        Dataset::new(format!("{name} lines"), GeometryType::Polyline, fields()),
        Dataset::new(format!("{name} polygons"), GeometryType::Polygon, fields()),
    ];
    let mut excess_points = 0usize;
    let (mut skipped, mut without, mut lost_holes) = (0usize, 0usize, 0usize);
    // Details of items that are kept, left out because this reader doesn't read them.
    let mut left_out = LeftOut::new();
    for item in root.descendants().filter(|n| n.is_element() && matches!(local(n), "item" | "entry")) {
        match place(&item, &mut lost_holes, &mut excess_points) {
            Ok(Some(g)) => {
                let i = match g.kind() {
                    GeometryType::Polyline => 1,
                    GeometryType::Polygon => 2,
                    _ => 0,
                };
                if let Some(ds) = layers.get_mut(i) {
                    let picked = pick(&item);
                    ds.push_next(Some(g), attrs(&picked));
                    count_left_out(&item, &picked, &mut left_out);
                }
            }
            Ok(None) => without += 1,
            Err(()) => skipped += 1,
        }
    }
    let mut report = ReadReport { skipped, ..ReadReport::default() };
    if excess_points > 0 {
        let (pairs, verb) = if excess_points == 1 { ("pair", "was") } else { ("pairs", "were") };
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedGeometry,
            format!("{excess_points} excess GeoRSS Point coordinate {pairs} {verb} left out"),
        ));
    }
    if skipped > 0 {
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedFeature,
            format!("{skipped} items had places that couldn't be read"),
        ));
    }
    if without > 0 {
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedFeature,
            format!("{without} items have no place and were left out"),
        ));
    }
    if lost_holes > 0 {
        let what = if lost_holes == 1 {
            "1 hole in a polygon was unreadable and left out".to_string()
        } else {
            format!("{lost_holes} holes in polygons were unreadable and left out")
        };
        report.messages.push(crate::loss::Note::loss(crate::loss::LossCode::DroppedRing, what));
    }
    if !left_out.is_empty() {
        report.messages.push(crate::loss::Note::loss(
            crate::loss::LossCode::DroppedElement,
            format!("{name}: GeoRSS details this reader doesn't keep were left out: {}", left_out_list(&left_out)),
        ));
    }
    // What the file as a whole said goes with its first layer only.
    let out: Vec<(Dataset, ReadReport)> = layers
        .into_iter()
        .filter(|d| !d.features.is_empty())
        .enumerate()
        .map(|(i, d)| (d, if i == 0 { report.clone() } else { ReadReport::default() }))
        .collect();
    if out.is_empty() {
        return Err(DataError::Format(format!("{file_name}: no items with a place")));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_loss_excess_point_pairs_are_counted() {
        for place in [
            "<georss:point>1 2 3 4 5 6</georss:point>",
            "<georss:where><gml:Point><gml:pos>1 2 3 4 5 6</gml:pos></gml:Point></georss:where>",
        ] {
            let xml = format!(
                r#"<rss xmlns:georss="http://www.georss.org/georss" xmlns:gml="http://www.opengis.net/gml"><channel><item><title>kept</title>{place}</item></channel></rss>"#
            );
            let layers = read("a.rss", xml.as_bytes()).unwrap();
            assert_eq!(layers.len(), 1);
            assert_eq!(layers[0].0.features[0].geometry, Some(Geometry::Point(Coord::new(2.0, 1.0))));
            assert_eq!(layers[0].0.value(0, 0), &Value::Text("kept".into()));
            assert_eq!(layers[0].1.messages.texts().collect::<Vec<_>>(), ["2 excess GeoRSS Point coordinate pairs were left out"]);
            let clean = xml.replace("1 2 3 4 5 6", "1 2");
            assert!(read("a.rss", clean.as_bytes()).unwrap()[0].1.messages.is_empty());
        }
    }

    const RSS: &str = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:gml="http://www.opengis.net/gml" xmlns:geo="http://www.w3.org/2003/01/geo/wgs84_pos#">
<channel><title>Quakes</title>
<item><title>M 4.5</title><link>https://example.com/1</link><pubDate>Mon, 12 Oct 2026 10:00:00 GMT</pubDate><georss:point>45.25 -110.5</georss:point></item>
<item><title>Road</title><georss:line>45 -110 46 -111 47 -111</georss:line></item>
<item><title>Area</title><georss:polygon>45 -110 46 -110 46 -111 45 -110</georss:polygon></item>
<item><title>Box</title><georss:box>42 -71 43 -69</georss:box></item>
<item><title>GML</title><georss:where><gml:Point><gml:pos>10 20</gml:pos></gml:Point></georss:where></item>
<item><title>W3C</title><geo:lat>-33.9</geo:lat><geo:long>151.2</geo:long></item>
<item><title>Bad</title><georss:point>95 0</georss:point></item>
<item><title>None</title></item>
</channel></rss>"#;

    #[test]
    fn reads_rss() {
        assert!(looks_like_georss(RSS));
        let layers = read("q.rss", RSS.as_bytes()).unwrap();
        let names: Vec<&str> = layers.iter().map(|(d, _)| d.name.as_str()).collect();
        assert_eq!(names, ["q points", "q lines", "q polygons"]);
        let points = &layers[0].0;
        assert_eq!(points.features.len(), 3);
        assert_eq!(points.features[0].geometry, Some(Geometry::Point(Coord::new(-110.5, 45.25))));
        assert_eq!(points.features[0].attrs[1], Value::Text("https://example.com/1".into()));
        assert_eq!(points.features[0].attrs[3], Value::Text("Mon, 12 Oct 2026 10:00:00 GMT".into()));
        assert_eq!(layers[2].0.features.len(), 2, "polygon and box");
        let rep = &layers[0].1;
        assert_eq!(rep.skipped, 1);
        assert!(rep.messages.iter().any(|m| m.contains("1 items have no place")));
    }

    /// An Atom entry's page is its `alternate` link, not the first one listed (`self`, `edit`),
    /// and an item filed under several categories keeps them all.
    #[test]
    fn the_page_link_and_every_category_are_kept() {
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:georss="http://www.georss.org/georss">
<entry><title>Quake</title><link rel="self" href="https://x.org/feed/1.atom"/><link rel="enclosure" href="https://x.org/1.kml"/>
<link rel="alternate" href="https://x.org/event/1"/><category term="Past Hour"/><category term="Magnitude 4"/><category term="Past Hour"/>
<georss:point>45 -110</georss:point></entry>
<entry><title>Only self</title><link rel="self" href="https://x.org/feed/2.atom"/><georss:point>46 -110</georss:point></entry>
<entry><title>Empty first</title><link rel="self" href="https://x.org/feed/3.atom"/><link rel="alternate" href=""/><link rel="alternate" href="https://x.org/event/3"/><georss:point>47 -110</georss:point></entry>
<entry><title>Bare then alternate</title><link href="https://x.org/other/4"/><link rel="alternate" href="https://x.org/event/4"/><georss:point>48 -110</georss:point></entry>
</feed>"#;
        let layers = read("q.atom", atom.as_bytes()).unwrap();
        let points = &layers[0].0;
        assert_eq!(points.features[0].attrs[1], Value::Text("https://x.org/event/1".into()));
        assert_eq!(points.features[0].attrs[5], Value::Text("Past Hour; Magnitude 4".into()));
        // With no page link, the one link there is still kept.
        assert_eq!(points.features[1].attrs[1], Value::Text("https://x.org/feed/2.atom".into()));
        assert_eq!(points.features[1].attrs[5], Value::Null);
        // An empty href is no address, so the search goes on to the next alternate link.
        assert_eq!(points.features[2].attrs[1], Value::Text("https://x.org/event/3".into()));
        // An explicit alternate link comes before a link without rel.
        assert_eq!(points.features[3].attrs[1], Value::Text("https://x.org/event/4".into()));
        // RSS: the link is the element's text, and a lone category is as before.
        let rss = r#"<rss xmlns:georss="http://www.georss.org/georss"><channel><item><title>A</title><link>https://x.org/a</link>
<category>Roads</category><georss:point>45 -110</georss:point></item></channel></rss>"#;
        let layers = read("a.rss", rss.as_bytes()).unwrap();
        assert_eq!(layers[0].0.features[0].attrs[1], Value::Text("https://x.org/a".into()));
        assert_eq!(layers[0].0.features[0].attrs[5], Value::Text("Roads".into()));
    }

    #[test]
    fn reads_atom_with_gml() {
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:georss="http://www.georss.org/georss" xmlns:gml="http://www.opengis.net/gml">
<entry><title>Lake</title><link href="https://x.org/lake"/><updated>2026-10-01</updated><id>urn:1</id>
<georss:where><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>45 -110 46 -110 46 -111 45 -110</gml:posList></gml:LinearRing></gml:exterior>
<gml:interior><gml:LinearRing><gml:posList>45.4 -110.4 45.6 -110.4 45.6 -110.6 45.4 -110.4</gml:posList></gml:LinearRing></gml:interior></gml:Polygon></georss:where></entry>
<entry><title>Env</title><georss:where><gml:Envelope><gml:lowerCorner>42 -71</gml:lowerCorner><gml:upperCorner>43 -69</gml:upperCorner></gml:Envelope></georss:where></entry>
<entry><title>Trail</title><georss:where><gml:LineString><gml:posList>45 -110 46 -111</gml:posList></gml:LineString></georss:where></entry>
</feed>"#;
        let layers = read("a.atom", atom.as_bytes()).unwrap();
        assert_eq!(layers.len(), 2);
        let polys = &layers.iter().find(|(d, _)| d.name.ends_with("polygons")).unwrap().0;
        assert!(matches!(&polys.features[0].geometry, Some(Geometry::Polygon(p)) if p[0].len() == 2));
        assert_eq!(polys.features[0].attrs[1], Value::Text("https://x.org/lake".into()));
        assert_eq!(polys.features[0].attrs[4], Value::Text("urn:1".into()));
    }

    /// What an item carries besides what is read is said once for the feed, with its count and
    /// code: a depth in `georss:elev`, an author, an enclosure. What is read, in RSS's and Atom's
    /// spellings, a place given twice, an empty element and the details of an item left out whole
    /// are not, and what is read stays as it was.
    #[test]
    fn details_this_reader_doesnt_keep_are_said() {
        let lossy = r#"<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:dc="http://purl.org/dc/elements/1.1/">
<channel><title>Quakes</title>
<item><title>M 5.8</title><link>https://x.org/1</link><description>near</description><pubDate>Sat, 19 Dec 2026 21:36:22 GMT</pubDate>
<guid>urn:1</guid><category>Past Week</category><georss:point>38.91 43.7259</georss:point><georss:elev>-10000</georss:elev>
<georss:elev>-9000</georss:elev><dc:creator>us</dc:creator><enclosure url="https://x.org/1.jpg" length="1" type="image/jpeg"/></item>
<item><title>Fault</title><georss:line>45 -110 46 -111</georss:line><georss:elev>-5000</georss:elev></item>
<item><title>No place</title><georss:elev>-7000</georss:elev><author>left out whole</author></item>
</channel></rss>"#;
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:georss="http://www.georss.org/georss">
<entry><id>urn:1</id><title>M 5.8</title><updated>2026-12-22T06:13:27Z</updated><link rel="alternate" href="https://x.org/1"/>
<summary>near</summary><georss:point>38.91 43.7259</georss:point><georss:elev>-10000</georss:elev><category term="Past Week"/>
<author><name>us</name></author></entry>
</feed>"#;
        let clean = r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:georss="http://www.georss.org/georss"
 xmlns:gml="http://www.opengis.net/gml" xmlns:geo="http://www.w3.org/2003/01/geo/wgs84_pos#" xmlns:dc="http://purl.org/dc/elements/1.1/">
<title>Feed</title>
<entry><title>Atom</title><link rel="alternate" href="https://x.org/a"/><summary>short</summary><updated>2026-12-22T06:13:27Z</updated>
<id>urn:a</id><category term="Past Week"/><georss:where><gml:Point><gml:pos>38.91 43.7259</gml:pos></gml:Point></georss:where>
<georss:elev/><georss:radius> </georss:radius></entry>
<entry><title>W3C</title><content>long</content><published>2026-12-19T21:36:22Z</published><geo:lat>-33.9</geo:lat>
<geo:long>151.2</geo:long></entry>
<entry><title>Twice</title><dc:date>2026-12-19</dc:date><georss:point>-33.9 151.2</georss:point><geo:lat>-33.9</geo:lat>
<geo:lon>151.2</geo:lon></entry>
<entry><title>Holder</title><geo:Point><geo:lat>10</geo:lat><geo:long>20</geo:long></geo:Point></entry>
<entry><title>Line</title><georss:line>45 -110 46 -111</georss:line></entry>
<entry><title>Area</title><georss:polygon>45 -110 46 -110 46 -111 45 -110</georss:polygon></entry>
<entry><title>Box</title><georss:box>42 -71 43 -69</georss:box></entry>
</feed>"#;
        let said = |file: &str, xml: &str| -> Vec<Vec<String>> {
            let dropped = Some(crate::loss::LossCode::DroppedElement);
            let layers = read(file, xml.as_bytes()).unwrap();
            layers.iter().map(|(_, r)| r.messages.iter().filter(|m| m.loss == dropped).map(|m| m.as_str().to_string()).collect()).collect()
        };
        let text = |s: &str| Value::Text(s.into());
        // Two `georss:elev` on one item are one item, and the item with no place is said as
        // such, not also as left-out details.
        let details = "q: GeoRSS details this reader doesn't keep were left out: elev on 2 items, creator on 1 item, \
                       enclosure on 1 item";
        assert_eq!(said("q.rss", lossy), [vec![details.to_string()], Vec::new()], "once, with the first layer");
        let layers = read("q.rss", lossy.as_bytes()).unwrap();
        let quake = &layers[0].0.features[0];
        assert_eq!(quake.geometry, Some(Geometry::Point(Coord::new(43.7259, 38.91))));
        assert_eq!(
            quake.attrs,
            [text("M 5.8"), text("https://x.org/1"), text("near"), text("Sat, 19 Dec 2026 21:36:22 GMT"), text("urn:1"), text("Past Week")]
        );
        // An Atom entry is an item too, as the notices beside this one call it.
        assert_eq!(
            said("usgs.atom", atom),
            [["usgs: GeoRSS details this reader doesn't keep were left out: author on 1 item, elev on 1 item"]]
        );
        // A second place of another kind is a place the reader doesn't keep: a polygon beside
        // the point it reads, a W3C point beside the line it reads.
        let second = r#"<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:geo="http://www.w3.org/2003/01/geo/wgs84_pos#">
<channel><item><title>Both</title><georss:point>38.91 43.7259</georss:point>
<georss:polygon>45 -110 46 -110 46 -111 45 -110</georss:polygon></item>
<item><title>Fault</title><georss:line>45 -110 46 -111</georss:line><geo:lat>45</geo:lat><geo:long>-110</geo:long></item>
</channel></rss>"#;
        let places = "s: GeoRSS details this reader doesn't keep were left out: lat on 1 item, long on 1 item, polygon on 1 item";
        assert_eq!(said("s.rss", second), [vec![places.to_string()], Vec::new()]);
        // An element with a name that is read, but holding an address and nothing the reader takes
        // (its own or of an element inside it), is said. One marked as having no value (`xsi:nil`)
        // loses nothing, whatever else it carries; an attribute that is only named `nil` is kept.
        // An item inside an item is read as a feature of its own, so the outer one doesn't lose it.
        let media = r#"<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:media="http://search.yahoo.com/mrss/"
 xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<channel><item><title>A</title><georss:point>38.91 43.7259</georss:point><media:content url="https://x.org/1.jpg" type="image/jpeg"/>
<georss:elev xsi:nil="true" unit="m"/><georss:radius xsi:nil="false"/><summary type="html"></summary></item>
<item><title>B</title><georss:point>38.91 43.7259</georss:point><content type="xhtml"><div><img src="https://x.org/2.png"/></div></content></item>
<item><title>C</title><georss:point>38.91 43.7259</georss:point><link url="https://x.org/a"/><category href="https://x.org/tag"/>
<extra nil="payload"/></item>
<item><title>D</title><georss:point>38.91 43.7259</georss:point><georss:elev xsi:nil="true">5</georss:elev>
<item><title>Inside D</title><georss:point>38.91 43.7259</georss:point></item></item></channel></rss>"#;
        let addresses = "m: GeoRSS details this reader doesn't keep were left out: content on 2 items, category on 1 item, \
                         extra on 1 item, link on 1 item";
        assert_eq!(said("m.rss", media), [[addresses]]);
        // Everything read and nothing else: no notice, and each spelling's value is kept.
        let layers = read("c.atom", clean.as_bytes()).unwrap();
        let notes: Vec<&str> = layers.iter().flat_map(|(_, r)| r.messages.texts()).collect();
        assert!(notes.is_empty(), "{notes:?}");
        let points = &layers[0].0;
        assert_eq!(points.features.len(), 4);
        assert_eq!(
            points.features[0].attrs,
            [text("Atom"), text("https://x.org/a"), text("short"), text("2026-12-22T06:13:27Z"), text("urn:a"), text("Past Week")]
        );
        assert_eq!(points.features[1].attrs[2], text("long"));
        assert_eq!(points.features[1].attrs[3], text("2026-12-19T21:36:22Z"));
        assert_eq!(points.features[2].attrs[3], text("2026-12-19"));
    }

    /// What a one-item feed's feature holds, and what its notice lists (empty without a notice).
    fn one(body: &str) -> (Vec<Value>, String) {
        let xml = format!(
            r#"<rss xmlns:georss="http://www.georss.org/georss" xmlns:media="http://search.yahoo.com/mrss/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><channel><item>{body}<georss:point>45 -110</georss:point></item></channel></rss>"#
        );
        let (layer, report) = read("f.rss", xml.as_bytes()).unwrap().remove(0);
        let mut said = String::new();
        for m in report.messages.iter() {
            assert_eq!(m.loss, Some(crate::loss::LossCode::DroppedElement), "{}", m.as_str());
            said = m.as_str().strip_prefix("f: GeoRSS details this reader doesn't keep were left out: ").unwrap().to_string();
        }
        (layer.features[0].attrs.clone(), said)
    }

    /// Checks each item's value of field `at` and what its notice lists.
    fn check(at: usize, cases: &[(&str, &str, &str)]) {
        for (body, value, said) in cases {
            let (attrs, got) = one(body);
            let value = if value.is_empty() { Value::Null } else { Value::Text((*value).into()) };
            assert_eq!((&attrs[at], got.as_str()), (&value, *said), "{body}");
        }
    }

    #[test]
    fn an_empty_element_or_blank_attribute_gives_way_to_a_value() {
        check(0, &[("<title/><title>Real</title>", "Real", "")]);
        check(
            1,
            &[
                (r#"<link href=" ">https://x.org/a</link>"#, "https://x.org/a", ""),
                ("<link/><link>https://x.org/a</link>", "https://x.org/a", ""),
            ],
        );
        check(2, &[("<description> </description><description>d</description>", "d", "")]);
        check(3, &[("<pubDate/><pubDate>2026</pubDate>", "2026", "")]);
        check(4, &[("<guid/><guid>urn:1</guid>", "urn:1", "")]);
        check(5, &[(r#"<category term="">Flood</category>"#, "Flood", "")]);
    }

    #[test]
    fn a_second_value_of_a_field_is_said() {
        check(0, &[("<title>A</title><title>B</title>", "A", "title on 1 item"), ("<title>A</title><title> A </title><title/>", "A", "")]);
        check(
            2,
            &[
                ("<summary>s</summary><content>c</content>", "s", "content on 1 item"),
                ("<summary>s</summary><content>s</content>", "s", ""),
                (r#"<summary>s</summary><content type="html"/>"#, "s", ""),
            ],
        );
        check(
            3,
            &[
                ("<updated>2026-02</updated><published>2026-01</published>", "2026-02", "published on 1 item"),
                ("<updated>2026-02</updated><published>2026-02</published>", "2026-02", ""),
            ],
        );
        check(4, &[("<id>urn:2</id><guid>urn:1</guid>", "urn:1", "id on 1 item"), ("<id>urn:1</id><guid>urn:1</guid>", "urn:1", "")]);
        check(
            1,
            &[
                (
                    r#"<link href="https://x.org/a"/><link rel="enclosure" href="https://x.org/a.kml"/>"#,
                    "https://x.org/a",
                    "link on 1 item",
                ),
                (r#"<link href="https://x.org/a"/><link rel="self" href=" https://x.org/a "/><link href=""/>"#, "https://x.org/a", ""),
                (r#"<link href="https://x.org/a"/>"#, "https://x.org/a", ""),
            ],
        );
    }

    #[test]
    fn a_plain_element_wins_over_media_rss() {
        check(0, &[("<media:title>M</media:title><title>T</title>", "T", "title on 1 item"), ("<media:title>M</media:title>", "M", "")]);
        check(
            2,
            &[
                ("<media:description>M</media:description><summary>S</summary>", "S", "description on 1 item"),
                ("<media:content>M</media:content><content>C</content>", "C", "content on 1 item"),
                ("<media:description>S</media:description><description>S</description>", "S", ""),
                ("<media:description>M</media:description>", "M", ""),
            ],
        );
        check(
            1,
            &[
                (
                    r#"<media:link rel="alternate" href="https://x.org/m"/><link>https://x.org/p</link>"#,
                    "https://x.org/p",
                    "link on 1 item",
                ),
                (
                    r#"<link>https://x.org/p</link><media:link rel="alternate" href="https://x.org/m"/>"#,
                    "https://x.org/p",
                    "link on 1 item",
                ),
                (
                    r#"<media:link rel="alternate" href="https://x.org/m"/><link href="https://x.org/p"/>"#,
                    "https://x.org/p",
                    "link on 1 item",
                ),
                (r#"<media:link rel="alternate" href="https://x.org/m"/>"#, "https://x.org/m", ""),
            ],
        );
    }

    #[test]
    fn a_category_label_of_its_own_is_said() {
        check(
            5,
            &[
                (r#"<category term="eq" label="Earthquake"/>"#, "eq", "category label on 1 item"),
                (r#"<category term="" label="Flood"/>"#, "", "category label on 1 item"),
                (r#"<category term="Flood" label="Flood"/>"#, "Flood", ""),
                (r#"<category term="eq">Earthquake</category>"#, "eq", "category on 1 item"),
                (r#"<category term="eq">eq</category>"#, "eq", ""),
            ],
        );
    }

    #[test]
    fn addresses_inside_read_text_are_said() {
        let inside = "addresses inside summary on 1 item";
        check(
            2,
            &[
                (r#"<summary type="xhtml"><div><a href="https://x.org/a">read more</a></div></summary>"#, "read more", inside),
                (r#"<summary type="xhtml"><div>see<img src="https://x.org/1.png"/></div></summary>"#, "see", inside),
                (
                    r#"<summary>s</summary><content type="xhtml"><a href="https://x.org/a">s</a></content>"#,
                    "s",
                    "addresses inside content on 1 item",
                ),
                (r#"<summary type="xhtml"><a href="https://x.org/a">https://x.org/a</a></summary>"#, "https://x.org/a", ""),
                (r#"<summary type="html">&lt;a href="x"&gt;m&lt;/a&gt;</summary>"#, r#"<a href="x">m</a>"#, ""),
            ],
        );
        check(
            1,
            &[
                (r#"<link href=" "><a href="https://x.org/a">page</a></link>"#, "page", "addresses inside link on 1 item"),
                (r#"<link href="https://x.org/a">Read the story</link>"#, "https://x.org/a", "link on 1 item"),
                (
                    r#"<link href="https://x.org/a"/><link href="https://x.org/a">Read the story</link>"#,
                    "https://x.org/a",
                    "link on 1 item",
                ),
                (r#"<link href="https://x.org/a">https://x.org/a</link>"#, "https://x.org/a", ""),
                (r#"<link href="https://x.org/a"/>"#, "https://x.org/a", ""),
                (r#"<link href="https://x.org/a?q=1 2"/>"#, "https://x.org/a?q=1 2", ""),
            ],
        );
    }

    #[test]
    fn nested_items_and_nil_subtrees_hold_nothing_for_the_outer_item() {
        check(
            0,
            &[
                ("<x><item><title>in</title><georss:point>1 2</georss:point></item></x><title>out</title>", "out", ""),
                (r#"<x><y><entry><title>t</title><georss:point>1 2</georss:point></entry></y></x><title>out</title>"#, "out", ""),
                (r#"<x><y xsi:nil="true"><z a="1">5</z></y></x><title>out</title>"#, "out", ""),
                (r#"<title>out</title><media:content><media:thumbnail xsi:nil="true" url="u"/></media:content>"#, "out", ""),
                (r#"<x><y xsi:nil="false">5</y></x><title>out</title>"#, "out", "x on 1 item"),
                (r#"<title xsi:nil="true">junk</title><title>Real</title>"#, "Real", ""),
                (r#"<title xsi:nil="true">junk</title>"#, "", ""),
            ],
        );
        check(2, &[(r#"<description/><description><x xsi:nil="true">ignored</x></description><summary>Real</summary>"#, "Real", "")]);
        check(1, &[(r#"<link href=" "><x xsi:nil="true">ignored</x></link><link href="https://x.org/a"/>"#, "https://x.org/a", "")]);
        check(5, &[(r#"<category xsi:nil="true" term="bad"/><category term="good"/>"#, "good", "")]);
    }

    #[test]
    fn details_nested_to_the_parsers_limit_are_said() {
        // `rss`, `channel` and `item` are three of the levels.
        let n = crate::xml::MAX_DEPTH - 3;
        let nested = |inside: &str| format!("{}{inside}{}", "<x>".repeat(n), "</x>".repeat(n));
        assert_eq!(one(&nested("deep")).1, "x on 1 item");
        assert_eq!(one(&nested("")).1, "");
    }

    #[test]
    fn many_left_out_kinds_respect_the_cap_without_double_counting() {
        let cap = crate::xml::MAX_LEFT_OUT_KINDS;
        let mut extra: String = (0..cap + 20).map(|i| format!("<t{i:04}>1</t{i:04}>")).collect();
        // Repeat a tracked kind twice on the same item to ensure it still counts once per item.
        extra.push_str("<t0000>2</t0000>");
        let (_, got) = one(&extra);
        let tail = format!("at least {} more kinds (from first {cap} tracked)", cap - 6 + 1);
        assert!(got.contains("t0000 on 1 item"), "{got}");
        assert!(got.ends_with(&tail), "{got}");
    }

    #[test]
    fn junk_is_refused() {
        assert!(read("x.rss", b"<html></html>").is_err());
        assert!(read("x.rss", b"<rss><channel><item><title>x</title></item></channel></rss>").is_err(), "no places");
        assert!(read("x.rss", b"\xff\xfe").is_err());
        let truncated: Vec<u8> = RSS.bytes().take(RSS.len() / 2).collect();
        assert!(read("x.rss", &truncated).is_err());
        assert_eq!(lat_lons("1 2 3"), None);
        assert_eq!(lat_lons("nan 2"), None);
    }

    #[test]
    fn unreadable_interior_ring_is_said() {
        let feed = |hole: &str| {
            format!(
                r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:gml="http://www.opengis.net/gml">
<channel><title>Zoning</title>
<item><title>Park</title><georss:where><gml:Polygon>
  <gml:exterior><gml:LinearRing><gml:posList>45 -110 46 -110 46 -111 45 -110</gml:posList></gml:LinearRing></gml:exterior>
  <gml:interior><gml:LinearRing><gml:posList>{hole}</gml:posList></gml:LinearRing></gml:interior>
</gml:Polygon></georss:where></item>
</channel></rss>"#
            )
        };

        let lossy = read("lossy.rss", feed("bad coords").as_bytes()).unwrap();
        assert_eq!(lossy[0].0.features.len(), 1);
        assert!(lossy[0].0.features[0].geometry.is_some());
        assert!(
            lossy[0].1.messages.iter().any(|m| m.loss == Some(crate::loss::LossCode::DroppedRing)
                && m.text.contains("1 hole in a polygon was unreadable and left out")),
            "{:?}",
            lossy[0].1.messages
        );

        let clean = read("clean.rss", feed("45.2 -110.2 45.8 -110.2 45.8 -110.8 45.2 -110.2").as_bytes()).unwrap();
        assert_eq!(clean[0].0.features.len(), 1);
        assert!(clean[0].1.messages.iter().all(|m| m.loss.is_none()));

        let multi = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:gml="http://www.opengis.net/gml">
<channel><title>Zoning</title>
<item><title>Park</title><georss:where><gml:Polygon>
  <gml:exterior><gml:LinearRing><gml:posList>45 -110 46 -110 46 -111 45 -110</gml:posList></gml:LinearRing></gml:exterior>
  <gml:interior><gml:LinearRing><gml:posList>bad one</gml:posList></gml:LinearRing></gml:interior>
  <gml:interior><gml:LinearRing><gml:posList>bad two</gml:posList></gml:LinearRing></gml:interior>
</gml:Polygon></georss:where></item>
</channel></rss>"#;
        let lossy_multi = read("multi.rss", multi.as_bytes()).unwrap();
        assert!(
            lossy_multi[0]
                .1
                .messages
                .iter()
                .any(|m| m.loss.is_some() && m.text.contains("2 holes in polygons were unreadable and left out")),
            "{:?}",
            lossy_multi[0].1.messages
        );

        let mixed = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:georss="http://www.georss.org/georss" xmlns:gml="http://www.opengis.net/gml">
<channel><title>Zoning</title>
<item><title>Park</title><georss:where><gml:Polygon>
  <gml:exterior><gml:LinearRing><gml:posList>45 -110 46 -110 46 -111 45 -110</gml:posList></gml:LinearRing></gml:exterior>
  <gml:interior><gml:LinearRing><gml:posList>45.2 -110.2 45.8 -110.2 45.8 -110.8 45.2 -110.2</gml:posList></gml:LinearRing></gml:interior>
  <gml:interior><gml:LinearRing><gml:posList>corrupt hole</gml:posList></gml:LinearRing></gml:interior>
</gml:Polygon></georss:where></item>
</channel></rss>"#;
        let mixed_lossy = read("mixed.rss", mixed.as_bytes()).unwrap();
        assert!(
            mixed_lossy[0]
                .1
                .messages
                .iter()
                .any(|m| m.loss.is_some() && m.text.contains("1 hole in a polygon was unreadable and left out")),
            "{:?}",
            mixed_lossy[0].1.messages
        );
        match &mixed_lossy[0].0.features[0].geometry {
            Some(Geometry::Polygon(polys)) => assert_eq!(polys[0].len(), 2, "must keep exterior and valid interior ring"),
            other => panic!("expected polygon, got {other:?}"),
        }
    }
}
