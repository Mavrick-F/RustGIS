//! OGC API: Features, Parts 1 (OGC 17-069r4) and 2 (OGC 18-058r1), and Tiles, Part 1
//! (OGC 20-057), read-only, from the standards' text.

use std::sync::Arc;

use rustgis_data::loss::LossCode;
use rustgis_data::raster::Crs;
use rustgis_data::{DateTime, FieldType, Geometry, GeometryType, ValueRef, query};
use rustgis_geom::{Coord, Extent};
use serde_json::{Map as Object, Value as Json, json};

use crate::auth::Refused;
use crate::esri::{geojson, internal, losses_json, with_losses};
use crate::http::{Request, Response, encode};
use crate::search::{self, Area, Filter, Relation};
use crate::server::{Asked, Server};
use crate::tiles;
use crate::world::Served;

const PAGE: usize = 10;
const MAX_PAGE: usize = 10_000;
/// Most vertices one page may have.
const MAX_VERTICES: usize = 2_000_000;
const CRS84: &str = "http://www.opengis.net/def/crs/OGC/1.3/CRS84";
const GEOJSON: &str = "application/geo+json";
const OPENAPI: &str = "application/vnd.oai.openapi+json;version=3.0";
const MVT: &str = "application/vnd.mapbox-vector-tile";
const QUAD: &str = "WebMercatorQuad";
const QUAD_URI: &str = "http://www.opengis.net/def/tilematrixset/OGC/1.0/WebMercatorQuad";

/// A refusal: a status and why.
type Stop = (u16, String);
type Answer = Result<Response, Stop>;

fn bad(why: impl Into<String>) -> Stop {
    (400, why.into())
}

fn none(what: &str) -> Stop {
    (404, format!("there is no {what}"))
}

pub fn answer(server: &Server, r: &Request, path: &[&str]) -> Response {
    let caller = match server.auth.caller(r) {
        Ok(c) => c,
        Err(Refused::Failed(e)) => return refusal(500, &internal(e).message),
        Err(Refused::Wait) => return refusal(429, "too many wrong passwords: try again in a minute"),
        Err(_) => return sign_in(),
    };
    let asked = Asked::new(server, r, caller);
    let any = asked.readable().next().is_some();
    if !any && asked.caller.is_anonymous() {
        return sign_in();
    }
    if r.method == "POST" {
        return refusal(405, "OGC API layers are read here: edit through the FeatureServer address").with("Allow", "GET, HEAD, OPTIONS");
    }
    route(&asked, path).unwrap_or_else(|(status, why)| refusal(status, &why))
}

fn sign_in() -> Response {
    refusal(401, "sign in").with("WWW-Authenticate", "Basic realm=\"RustGIS\", charset=\"UTF-8\"")
}

fn refusal(status: u16, why: &str) -> Response {
    let said = json!({"code": status.to_string(), "description": why, "title": why, "status": status});
    Response { status, ..Response::json(&said) }
}

fn route(asked: &Asked, path: &[&str]) -> Answer {
    // The one format each address has; asked for by `f`, as links here never need to.
    let only = |names: &[&str]| match asked.request.param("f") {
        Some(f) if !names.contains(&f) => Err(bad(format!("f={f}: this address answers with {}", names.join(" or ")))),
        _ => Ok(()),
    };
    if !matches!(path, ["collections", _, "tiles", _, _, _, _] | ["tiles", _, _, _, _]) {
        only(&["json", "geojson"])?;
    }
    match path {
        [] => allow(asked, &[]).map(|()| landing(asked)),
        ["conformance"] => allow(asked, &[]).map(|()| conformance()),
        ["api"] => allow(asked, &[]).map(|()| {
            let mut r = Response::json(&api(asked));
            r.content_type = OPENAPI.into();
            r
        }),
        ["collections"] => {
            allow(asked, &[])?;
            let all: Vec<Json> = asked.readable().map(|l| collection(asked, l)).collect();
            Ok(Response::json(
                &json!({"links": [link(asked, "self", "application/json", "/collections", "This list")], "collections": all}),
            ))
        }
        ["collections", id] => {
            let l = named(asked, id)?;
            allow(asked, &[]).map(|()| Response::json(&collection(asked, &l)))
        }
        ["collections", id, "items"] => items(asked, &*named(asked, id)?),
        ["collections", id, "items", feature] => item(asked, &*named(asked, id)?, feature),
        ["tileMatrixSets"] => {
            allow(asked, &[])?;
            let set = json!({"id": QUAD, "title": "Google Maps Compatible for the World", "uri": QUAD_URI, "links": [link(asked, "self", "application/json", &format!("/tileMatrixSets/{QUAD}"), "The tile matrix set")]});
            Ok(Response::json(&json!({"tileMatrixSets": [set]})))
        }
        ["tileMatrixSets", QUAD] => allow(asked, &[]).map(|()| Response::json(&quad())),
        ["tiles"] => tilesets(asked, None),
        ["tiles", QUAD] => tileset(asked, None),
        ["tiles", QUAD, z, y, x] => tile(asked, None, [z, y, x]),
        ["collections", id, "tiles"] => tilesets(asked, Some(named(asked, id)?)),
        ["collections", id, "tiles", QUAD] => tileset(asked, Some(named(asked, id)?)),
        ["collections", id, "tiles", QUAD, z, y, x] => tile(asked, Some(named(asked, id)?), [z, y, x]),
        _ => Err(none("such address")),
    }
}

/// Refuses parameters an address doesn't have: one misspelled would otherwise be left out unsaid.
fn allow(asked: &Asked, names: &[&str]) -> Result<(), Stop> {
    match asked.request.query.iter().find(|(k, _)| !names.contains(&k.as_str()) && !["f", "token"].contains(&k.as_str())) {
        Some((k, _)) => Err(bad(format!("there is no parameter '{k}' here"))),
        None => Ok(()),
    }
}

fn named(asked: &Asked, id: &str) -> Result<Arc<Served>, Stop> {
    asked.readable().find(|l| l.slug == id).cloned().ok_or_else(|| none(&format!("collection '{id}'")))
}

fn address(asked: &Asked, path: &str) -> String {
    format!("{}/ogc{path}", asked.request.base(asked.server.trust_proxy))
}

fn link(asked: &Asked, rel: &str, ty: &str, path: &str, title: &str) -> Json {
    json!({"rel": rel, "type": ty, "href": address(asked, path), "title": title})
}

fn landing(asked: &Asked) -> Response {
    let j = "application/json";
    Response::json(&json!({
        "title": asked.world.title, "description": "Layers of a RustGIS project",
        "links": [
            link(asked, "self", j, "", "This page"),
            link(asked, "service-desc", OPENAPI, "/api", "The API's definition"),
            link(asked, "conformance", j, "/conformance", "The standards this server follows"),
            link(asked, "data", j, "/collections", "The layers"),
            link(asked, "http://www.opengis.net/def/rel/ogc/1.0/tilesets-vector", j, "/tiles", "Vector tiles of all layers"),
            link(asked, "http://www.opengis.net/def/rel/ogc/1.0/tiling-schemes", j, "/tileMatrixSets", "Tile matrix sets"),
        ],
    }))
}

fn conformance() -> Response {
    let classes: Vec<String> = ["core", "oas30", "geojson"]
        .iter()
        .map(|c| format!("http://www.opengis.net/spec/ogcapi-features-1/1.0/conf/{c}"))
        .chain(["http://www.opengis.net/spec/ogcapi-features-2/1.0/conf/crs".to_string()])
        .chain([
            "http://www.opengis.net/spec/ogcapi-common-1/1.0/conf/core".into(),
            "http://www.opengis.net/spec/ogcapi-common-2/1.0/conf/collections".into(),
        ])
        .chain(
            ["core", "tileset", "tilesets-list", "dataset-tilesets", "geodata-tilesets", "mvt", "oas30"]
                .iter()
                .map(|c| format!("http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/{c}")),
        )
        .chain([
            "http://www.opengis.net/spec/tms/2.0/conf/tilematrixset".into(),
            "http://www.opengis.net/spec/tms/2.0/conf/json-tilematrixset".into(),
        ])
        .collect();
    Response::json(&json!({"conformsTo": classes}))
}

/// A system's address, or `None` for one without an EPSG code.
fn crs_uri(crs: Crs) -> Option<String> {
    match crs.epsg() {
        0 => None,
        code => Some(format!("http://www.opengis.net/def/crs/EPSG/0/{code}")),
    }
}

/// The latitude Web Mercator ends at.
const MERCATOR_ENDS: f64 = 85.06;

/// The systems a layer is given in: its own is among them. Web Mercator isn't for a layer that
/// reaches past where it ends, which it could only give cut. EPSG:4326 is CRS84 with its axes
/// turned round, which clients disagree on, so CRS84 alone stands for it.
fn crs_list(l: &Served) -> Vec<String> {
    let mut out = vec![CRS84.to_string()];
    let e = lonlat_extent(l);
    let mercator = e.is_empty() || (e.min_y >= -MERCATOR_ENDS && e.max_y <= MERCATOR_ENDS);
    let own = Some(l.crs()).filter(|c| *c != Crs::LonLat);
    for uri in [mercator.then_some(Crs::WebMercator), own].into_iter().flatten().filter_map(crs_uri) {
        if !out.contains(&uri) {
            out.push(uri);
        }
    }
    out
}

fn lonlat_extent(l: &Served) -> Extent {
    if l.extent.is_empty() { l.extent } else { l.to_lonlat.extent(&l.extent) }
}

/// A system named by a client, and whether its places are given y first, as EPSG has geographic
/// ones and OGC API must.
#[derive(Clone, Copy)]
struct Named {
    crs: Crs,
    y_first: bool,
}

fn read_crs(l: &Served, uri: &str, param: &str) -> Result<Named, Stop> {
    if uri == CRS84 {
        return Ok(Named { crs: Crs::LonLat, y_first: false });
    }
    let known = crs_list(l);
    let code = known.iter().find(|k| *k == uri).and_then(|k| k.rsplit('/').next()).and_then(|c| c.parse().ok()).and_then(Crs::from_epsg);
    let crs = code.ok_or_else(|| bad(format!("{param}: the collection isn't given in '{uri}'")))?;
    Ok(Named { crs, y_first: crs.is_geographic() })
}

fn collection(asked: &Asked, l: &Served) -> Json {
    let e = lonlat_extent(l);
    let mut extent = Object::new();
    if !e.is_empty() {
        let bbox = [e.min_x.clamp(-180.0, 180.0), e.min_y.clamp(-90.0, 90.0), e.max_x.clamp(-180.0, 180.0), e.max_y.clamp(-90.0, 90.0)];
        extent.insert("spatial".into(), json!({"bbox": [bbox], "crs": CRS84}));
    }
    let base = format!("/collections/{}", encode(&l.slug));
    let mut out = json!({
        "id": l.slug, "title": l.name, "itemType": "feature", "crs": crs_list(l), "extent": extent,
        "links": [
            link(asked, "self", "application/json", &base, &l.name),
            link(asked, "items", GEOJSON, &format!("{base}/items"), "The features"),
            link(asked, "http://www.opengis.net/def/rel/ogc/1.0/tilesets-vector", "application/json", &format!("{base}/tiles"), "Vector tiles"),
        ],
    });
    if let Some(o) = out.as_object_mut() {
        if let Some(uri) = crs_uri(l.crs()) {
            // Longitude/latitude is held x first, which is CRS84.
            o.insert("storageCrs".into(), json!(if l.crs() == Crs::LonLat { CRS84.to_string() } else { uri }));
        }
        if !l.losses.is_empty() {
            o.insert("description".into(), json!(l.losses.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ")));
        }
    }
    out
}

/// A `bbox`: four numbers, or six with heights, which are left out. A box over the antimeridian
/// (west greater than east) is two.
fn boxes(text: &str, named: Named) -> Result<Vec<Extent>, Stop> {
    let n: Vec<f64> = text
        .split(',')
        .map(|n| n.trim().parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect::<Option<_>>()
        .ok_or_else(|| bad("bbox: numbers with commas between"))?;
    let [mut a, mut b, mut c, mut d] = match n.as_slice() {
        [a, b, c, d] | [a, b, _, c, d, _] => [*a, *b, *c, *d],
        _ => return Err(bad("bbox: four numbers, or six")),
    };
    if named.y_first {
        (a, b, c, d) = (b, a, d, c);
    }
    if b > d {
        return Err(bad("bbox: the lower side is above the upper one"));
    }
    let of = |min_x, max_x| Extent { min_x, min_y: b, max_x, max_y: d };
    match (a <= c, named.crs.is_geographic()) {
        (true, _) => Ok(vec![of(a, c)]),
        (false, true) => Ok(vec![of(a, 180.0), of(-180.0, c)]),
        (false, false) => Err(bad("bbox: the left side is right of the right one")),
    }
}

/// A `datetime`: a moment, or an interval with `..` or nothing for an open end; in microseconds.
fn moment_or_span(text: &str) -> Result<(i64, i64), Stop> {
    let moment = |t: &str, open: i64| match t.trim() {
        "" | ".." => Ok(open),
        t => DateTime::parse(t).map(|d| d.sort_key()).ok_or_else(|| bad(format!("datetime: '{t}' isn't an RFC 3339 date and time"))),
    };
    let day = 86_400_000_000 - 1;
    // A day by itself is all of it.
    let end = |t: &str, open: i64| moment(t, open).map(|m| if t.trim().len() == 10 { m + day } else { m });
    let (from, to) = match text.split_once('/') {
        Some((a, b)) if a.trim().trim_matches('.').is_empty() && b.trim().trim_matches('.').is_empty() => {
            return Err(bad("datetime: an interval has at least one end"));
        }
        Some((a, b)) => (moment(a, i64::MIN)?, end(b, i64::MAX)?),
        None if ["", ".."].contains(&text.trim()) => return Err(bad("datetime: a moment, or an interval with a /")),
        None => (moment(text, 0)?, end(text, 0)?),
    };
    if from > to { Err(bad("datetime: the interval ends before it starts")) } else { Ok((from, to)) }
}

/// The layer's own date field, which is a feature's time; none for a layer without one.
fn time_field(l: &Served) -> Option<usize> {
    l.data.fields.iter().take(l.own.oid).position(|f| f.ty.is_temporal())
}

fn items(asked: &Asked, l: &Served) -> Answer {
    let r = asked.request;
    let known = ["limit", "offset", "bbox", "bbox-crs", "crs", "datetime"];
    let own_names: Vec<&str> = l.data.fields.iter().map(|f| f.name.as_str()).filter(|n| !known.contains(n)).collect();
    allow(asked, &[&known[..], &own_names[..]].concat())?;
    let given = |k: &str| r.query.iter().find(|(name, _)| name == k).map(|(_, v)| v.as_str());
    let whole =
        |k: &str| given(k).map(|v| v.trim().parse::<usize>().map_err(|_| bad(format!("{k}: '{v}' isn't a whole number")))).transpose();
    let limit = match whole("limit")? {
        Some(0) => return Err(bad("limit: at least 1")),
        n => n.unwrap_or(PAGE).min(MAX_PAGE),
    };
    let named = given("crs").map(|u| read_crs(l, u, "crs")).transpose()?.unwrap_or(Named { crs: Crs::LonLat, y_first: false });
    let box_crs = given("bbox-crs").map(|u| read_crs(l, u, "bbox-crs")).transpose()?.unwrap_or(Named { crs: Crs::LonLat, y_first: false });
    let mut rows = match given("bbox").map(|b| boxes(b, box_crs)).transpose()? {
        None => search::rows(l, &Filter::default()),
        Some(boxes) => {
            let mut rows = Vec::new();
            for e in boxes {
                let ring = [(e.min_x, e.min_y), (e.max_x, e.min_y), (e.max_x, e.max_y), (e.min_x, e.max_y), (e.min_x, e.min_y)];
                let shape = Geometry::Polygon(vec![vec![ring.iter().map(|&(x, y)| Coord { x, y }).collect()]]);
                let area = Area::new(l, shape, box_crs.crs, Relation::Intersects).map_err(|e| bad(format!("bbox: {e}")))?;
                rows.extend(search::rows(l, &Filter { area: Some(area), ..Filter::default() }));
            }
            rows.sort_unstable();
            rows.dedup();
            rows
        }
    };
    if let Some(text) = given("datetime") {
        let (from, to) = moment_or_span(text)?;
        if let Some(field) = time_field(l) {
            // A feature without a time isn't left out by one, as the standard has it.
            rows.retain(|&row| l.data.features.value(row, field).temporal_key().is_none_or(|t| (from..=to).contains(&t)));
        }
    }
    for (name, v) in r.query.iter().filter(|(k, _)| own_names.contains(&k.as_str())) {
        let field = search::field(&l.data, name).map_err(bad)?;
        let expression = query::parse(&format!("\"{}\" = '{}'", name.replace('"', "\"\""), v.replace('\'', "''")), &l.data)
            .map_err(|e| bad(format!("{name}: {e}")))?;
        rows.retain(|&row| match l.data.features.value(row, field) {
            // Text as it is written: the expression language would match it in any case.
            ValueRef::Text(t) => t == v,
            ValueRef::Bool(b) => rustgis_data::Value::yes_no(v) == Some(b),
            _ => query::eval(&expression, &l.data, row),
        });
    }
    let start = whole("offset")?.unwrap_or(0);
    let page = rows.get(start.min(rows.len())..(start + limit).min(rows.len())).unwrap_or_default();
    let vertices: usize = page.iter().filter_map(|&row| l.data.features.geometry(row)).map(Geometry::coord_count).sum();
    if vertices > MAX_VERTICES {
        return Err(bad(format!("that page would have {vertices} vertices, more than {MAX_VERTICES}: ask for a smaller limit")));
    }
    let mut lost = Vec::new();
    let features: Vec<Json> = page.iter().map(|&row| feature(l, row, named, &mut lost)).collect::<Result<_, _>>()?;
    let base = format!("/collections/{}/items", encode(&l.slug));
    let with_offset = |offset: usize| {
        let others = r.query.iter().filter(|(k, _)| k != "offset" && k != "limit" && k != "token");
        let mut q: Vec<String> = others.map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect();
        q.push(format!("limit={limit}"));
        q.push(format!("offset={offset}"));
        format!("{base}?{}", q.join("&"))
    };
    let mut links = vec![
        link(asked, "self", GEOJSON, &with_offset(start), "This page"),
        link(asked, "collection", "application/json", &format!("/collections/{}", encode(&l.slug)), &l.name),
    ];
    if start + page.len() < rows.len() {
        links.push(link(asked, "next", GEOJSON, &with_offset(start + limit), "Next page"));
    }
    if start > 0 {
        links.push(link(asked, "prev", GEOJSON, &with_offset(start.saturating_sub(limit)), "Previous page"));
    }
    let now = DateTime::with_offset(crate::writer::now_ms() / 1000 * 1_000_000, 0).map(|t| t.to_string());
    let mut out = json!({"type": "FeatureCollection", "links": links, "timeStamp": now, "numberMatched": rows.len(), "numberReturned": features.len(), "features": features});
    if !lost.is_empty()
        && let Some(o) = out.as_object_mut()
    {
        o.insert("rustgisLosses".into(), losses_json(&lost));
    }
    Ok(with_losses(geo_response(&out, given("crs")), &lost))
}

fn geo_response(v: &Json, crs: Option<&str>) -> Response {
    let mut out = Response::json(v).with("Content-Crs", format!("<{}>", crs.unwrap_or(CRS84)));
    out.content_type = GEOJSON.into();
    out
}

fn item(asked: &Asked, l: &Served, id: &str) -> Answer {
    allow(asked, &["crs"])?;
    let row = id.parse().ok().and_then(|id| l.row_of(id)).ok_or_else(|| none(&format!("feature '{id}'")))?;
    let given = asked.request.query.iter().find(|(k, _)| k == "crs").map(|(_, v)| v.as_str());
    let named = given.map(|u| read_crs(l, u, "crs")).transpose()?.unwrap_or(Named { crs: Crs::LonLat, y_first: false });
    // One a definition query leaves out isn't served.
    if search::rows(l, &Filter { ids: Some(vec![l.oid(row)]), ..Filter::default() }).is_empty() {
        return Err(none(&format!("feature '{id}'")));
    }
    let mut lost = Vec::new();
    let mut f = feature(l, row, named, &mut lost)?;
    if let Some(o) = f.as_object_mut() {
        let base = format!("/collections/{}", encode(&l.slug));
        let links = json!([
            link(asked, "self", GEOJSON, &format!("{base}/items/{id}"), "This feature"),
            link(asked, "collection", "application/json", &base, &l.name)
        ]);
        o.insert("links".into(), links);
    }
    Ok(with_losses(geo_response(&f, given), &lost))
}

fn feature(l: &Served, row: usize, named: Named, lost: &mut Vec<crate::world::Said>) -> Result<Json, Stop> {
    let shape = l.data.features.geometry(row).and_then(|g| {
        let to = l.crs().to(named.crs).ok()?;
        let there = to.whole_geometry(g).filter(Geometry::is_finite);
        if there.is_none() {
            crate::esri::lose(
                lost,
                LossCode::DroppedGeometry,
                "a feature has a place that can't be given in the coordinate system asked for",
            );
        }
        there
    });
    let geometry = shape.map_or(Json::Null, |g| {
        let mut out = geojson(&g);
        if named.y_first
            && let Some(c) = out.get_mut("coordinates")
        {
            y_first(c);
        }
        out
    });
    let properties: Object<String, Json> =
        l.data.fields.iter().enumerate().map(|(f, field)| (field.name.clone(), l.data.features.value(row, f).to_json())).collect();
    Ok(json!({"type": "Feature", "id": l.oid(row), "geometry": geometry, "properties": properties}))
}

/// Turns each place's x and y round.
fn y_first(v: &mut Json) {
    if let Some(a) = v.as_array_mut() {
        if a.first().is_some_and(Json::is_number) {
            a.swap(0, 1);
        } else {
            a.iter_mut().for_each(y_first);
        }
    }
}

/// The WebMercatorQuad tile matrix set, as OGC 17-083r4's annex D gives it.
fn quad() -> Json {
    let matrices: Vec<Json> = (0..=tiles::MAX_ZOOM)
        .map(|z| {
            let cell = 2.0 * tiles::HALF / 256.0 / f64::from(1u32 << z);
            json!({
                "id": z.to_string(), "scaleDenominator": cell / 0.000_28, "cellSize": cell, "cornerOfOrigin": "topLeft",
                "pointOfOrigin": [-tiles::HALF, tiles::HALF], "tileWidth": 256, "tileHeight": 256, "matrixWidth": 1u32 << z, "matrixHeight": 1u32 << z,
            })
        })
        .collect();
    json!({
        "id": QUAD, "title": "Google Maps Compatible for the World", "uri": QUAD_URI, "crs": "http://www.opengis.net/def/crs/EPSG/0/3857",
        "orderedAxes": ["X", "Y"], "wellKnownScaleSet": "http://www.opengis.net/def/wkss/OGC/1.0/GoogleMapsCompatible", "tileMatrices": matrices,
    })
}

fn tiles_path(l: Option<&Arc<Served>>) -> String {
    l.map_or_else(|| "/tiles".to_string(), |l| format!("/collections/{}/tiles", encode(&l.slug)))
}

fn tileset_json(asked: &Asked, l: Option<&Arc<Served>>, whole: bool) -> Json {
    let base = tiles_path(l);
    let title = l.map_or(asked.world.title.clone(), |l| l.name.clone());
    let mut links = vec![
        link(asked, "self", "application/json", &format!("{base}/{QUAD}"), "This tileset"),
        link(
            asked,
            "http://www.opengis.net/def/rel/ogc/1.0/tiling-scheme",
            "application/json",
            &format!("/tileMatrixSets/{QUAD}"),
            "Its tile matrix set",
        ),
    ];
    let mut item = link(asked, "item", MVT, "", "A tile");
    if let Some(o) = item.as_object_mut() {
        o.insert("href".into(), json!(format!("{}/{{tileMatrix}}/{{tileRow}}/{{tileCol}}", address(asked, &format!("{base}/{QUAD}")))));
        o.insert("templated".into(), json!(true));
    }
    links.push(item);
    let mut out = json!({"title": title, "dataType": "vector", "crs": "http://www.opengis.net/def/crs/EPSG/0/3857", "tileMatrixSetId": QUAD, "tileMatrixSetURI": QUAD_URI, "links": links});
    if whole && let Some(o) = out.as_object_mut() {
        let readable: Vec<&Arc<Served>> = l.map_or_else(|| asked.readable().collect(), |l| vec![l]);
        let layers: Vec<Json> = readable
            .iter()
            .map(|l| {
                let properties: Object<String, Json> = l
                    .data
                    .fields
                    .iter()
                    .map(|f| {
                        let ty = match f.ty {
                            FieldType::Integer => "integer",
                            FieldType::Double => "number",
                            FieldType::Boolean => "boolean",
                            _ => "string",
                        };
                        (f.name.clone(), json!({"type": ty}))
                    })
                    .collect();
                let dimension = match l.data.geometry_type {
                    GeometryType::Polygon => 2,
                    GeometryType::Polyline => 1,
                    _ => 0,
                };
                json!({"id": l.slug, "title": l.name, "dataType": "vector", "geometryDimension": dimension, "propertiesSchema": {"type": "object", "properties": properties}})
            })
            .collect();
        o.insert("layers".into(), json!(layers));
    }
    if let Some(o) = out.as_object_mut() {
        let limits: Vec<Json> = (0..=tiles::MAX_ZOOM)
            .map(|z| json!({"tileMatrix": z.to_string(), "minTileRow": 0, "maxTileRow": (1u32 << z) - 1, "minTileCol": 0, "maxTileCol": (1u32 << z) - 1}))
            .collect();
        o.insert("tileMatrixSetLimits".into(), json!(limits));
    }
    out
}

fn tilesets(asked: &Asked, l: Option<Arc<Served>>) -> Answer {
    allow(asked, &[])?;
    let own = link(asked, "self", "application/json", &tiles_path(l.as_ref()), "This list");
    Ok(Response::json(&json!({"links": [own], "tilesets": [tileset_json(asked, l.as_ref(), false)]})))
}

fn tileset(asked: &Asked, l: Option<Arc<Served>>) -> Answer {
    allow(asked, &[]).map(|()| Response::json(&tileset_json(asked, l.as_ref(), true)))
}

fn tile(asked: &Asked, l: Option<Arc<Served>>, at: [&&str; 3]) -> Answer {
    allow(asked, &["collections"])?;
    if let Some(f) = asked.request.param("f").filter(|f| !["mvt", "pbf"].contains(f)) {
        return Err(bad(format!("f={f}: tiles are mvt")));
    }
    let number = |t: &str, what: &str| t.parse::<u32>().map_err(|_| bad(format!("{what}: '{t}' isn't a whole number")));
    let [z, y, x] = at;
    let (z, y, x) = (number(z, "tileMatrix")?, number(y, "tileRow")?, number(x, "tileCol")?);
    let z = u8::try_from(z).ok().filter(|&z| tiles::exists(z, x, y)).ok_or_else(|| none("such tile"))?;
    let all: Vec<&Arc<Served>> = match (&l, asked.request.param("collections")) {
        (Some(l), _) => vec![l],
        (None, None) => asked.readable().collect(),
        (None, Some(names)) => {
            let names: Vec<&str> = names.split(',').map(str::trim).collect();
            let found: Vec<_> = asked.readable().filter(|l| names.contains(&l.slug.as_str())).collect();
            if found.len() != names.len() {
                return Err(bad("collections: one of them isn't here"));
            }
            found
        }
    };
    let t = asked.server.tiles.tile(&asked.world, &all, z, x, y).map_err(|e| (500, internal(e).message))?;
    Ok(with_losses(Response::new(200, MVT, t.bytes.as_ref().clone()), &t.losses).with("Cache-Control", "no-cache"))
}

/// The API's definition, in OpenAPI 3.0.
fn api(asked: &Asked) -> Json {
    let answer = |what: &str, ty: &str, schema: Json| json!({"200": {"description": what, "content": {ty: {"schema": schema}}}, "default": {"$ref": "#/components/responses/Error"}});
    let refer = |n: &str| json!({"$ref": format!("#/components/parameters/{n}")});
    let get = |id: &str, summary: &str, tag: &str, parameters: Vec<Json>, responses: Json| json!({"get": {"operationId": id, "summary": summary, "tags": [tag], "parameters": parameters, "responses": responses}});
    let object = json!({"type": "object"});
    let j = "application/json";
    let tile_params = |first: Vec<Json>| [first, vec![refer("tileMatrix"), refer("tileRow"), refer("tileCol")]].concat();
    let binary = json!({"type": "string", "format": "binary"});
    let mut paths = Object::new();
    let mut put = |path: String, v: Json| drop(paths.insert(path, v));
    put("/".into(), get("getLandingPage", "Landing page", "Server", vec![], answer("Links to the API", j, object.clone())));
    put(
        "/conformance".into(),
        get("getConformance", "Standards followed", "Server", vec![], answer("Conformance classes", j, object.clone())),
    );
    put("/collections".into(), get("getCollections", "The layers", "Data", vec![], answer("The layers", j, object.clone())));
    for l in asked.readable() {
        let (id, base) = (&l.slug, format!("/collections/{}", l.slug));
        put(base.clone(), get(&format!("describe.{id}"), &l.name, "Data", vec![], answer("The layer", j, object.clone())));
        let own: Vec<Json> = l
            .data
            .fields
            .iter()
            .filter(|f| !["limit", "offset", "bbox", "bbox-crs", "crs", "datetime"].contains(&f.name.as_str()))
            .map(|f| json!({"name": f.name, "in": "query", "required": false, "schema": {"type": "string"}, "style": "form", "explode": false}))
            .collect();
        let params = [["limit", "offset", "bbox", "bbox-crs", "crs", "datetime"].map(refer).to_vec(), own].concat();
        put(
            format!("{base}/items"),
            get(
                &format!("getFeatures.{id}"),
                &format!("Features of {}", l.name),
                "Data",
                params,
                answer("A page of features", GEOJSON, object.clone()),
            ),
        );
        put(
            format!("{base}/items/{{featureId}}"),
            get(
                &format!("getFeature.{id}"),
                &format!("A feature of {}", l.name),
                "Data",
                vec![refer("featureId"), refer("crs")],
                answer("The feature", GEOJSON, object.clone()),
            ),
        );
        put(
            format!("{base}/tiles"),
            get(&format!("{id}.collection.vector.getTileSetsList"), "Tilesets", "Tiles", vec![], answer("Tilesets", j, object.clone())),
        );
        put(
            format!("{base}/tiles/{QUAD}"),
            get(&format!("{id}.collection.vector.getTileSet"), "Tileset", "Tiles", vec![], answer("Tileset", j, object.clone())),
        );
        put(
            format!("{base}/tiles/{QUAD}/{{tileMatrix}}/{{tileRow}}/{{tileCol}}"),
            get(
                &format!("{id}.collection.vector.getTile"),
                "A tile",
                "Tiles",
                tile_params(vec![]),
                answer("The tile", MVT, binary.clone()),
            ),
        );
    }
    put(
        "/tileMatrixSets".into(),
        get("getTileMatrixSetsList", "Tile matrix sets", "Tiles", vec![], answer("Tile matrix sets", j, object.clone())),
    );
    put(
        format!("/tileMatrixSets/{QUAD}"),
        get("getTileMatrixSet", "Tile matrix set", "Tiles", vec![], answer("Tile matrix set", j, object.clone())),
    );
    put(
        "/tiles".into(),
        get("dataset.vector.getTileSetsList", "Tilesets of all layers", "Tiles", vec![], answer("Tilesets", j, object.clone())),
    );
    put(format!("/tiles/{QUAD}"), get("dataset.vector.getTileSet", "Tileset of all layers", "Tiles", vec![], answer("Tileset", j, object)));
    put(
        format!("/tiles/{QUAD}/{{tileMatrix}}/{{tileRow}}/{{tileCol}}"),
        get(
            "dataset.vector.getTile",
            "A tile of all layers",
            "Tiles",
            tile_params(vec![refer("collections")]),
            answer("The tile", MVT, binary),
        ),
    );
    let query_param = |name: &str, schema: Json| json!({"name": name, "in": "query", "required": false, "schema": schema, "style": "form", "explode": false});
    let path_param = |name: &str, schema: Json| json!({"name": name, "in": "path", "required": true, "schema": schema});
    let whole = json!({"type": "integer", "minimum": 0});
    json!({
        "openapi": "3.0.3", "info": {"title": asked.world.title, "version": env!("CARGO_PKG_VERSION")},
        "servers": [{"url": address(asked, "")}], "tags": [{"name": "Server"}, {"name": "Data"}, {"name": "Tiles"}],
        "paths": paths,
        "components": {
            "parameters": {
                "limit": query_param("limit", json!({"type": "integer", "minimum": 1, "maximum": MAX_PAGE, "default": PAGE})),
                "offset": query_param("offset", json!({"type": "integer", "minimum": 0, "default": 0})),
                "bbox": query_param("bbox", json!({"type": "array", "minItems": 4, "maxItems": 6, "oneOf": [{"minItems": 4, "maxItems": 4}, {"minItems": 6, "maxItems": 6}], "items": {"type": "number"}})),
                "bbox-crs": query_param("bbox-crs", json!({"type": "string", "format": "uri"})),
                "crs": query_param("crs", json!({"type": "string", "format": "uri"})),
                "datetime": query_param("datetime", json!({"type": "string"})),
                "collections": query_param("collections", json!({"type": "array", "items": {"type": "string"}})),
                "featureId": path_param("featureId", json!({"type": "string"})),
                "tileMatrix": path_param("tileMatrix", json!({"type": "string", "enum": (0..=tiles::MAX_ZOOM).map(|z| z.to_string()).collect::<Vec<_>>()})),
                "tileRow": path_param("tileRow", whole.clone()), "tileCol": path_param("tileCol", whole),
            },
            "responses": {"Error": {"description": "Why it wasn't answered", "content": {"application/json": {"schema": {"type": "object", "required": ["code"], "properties": {"code": {"type": "string"}, "description": {"type": "string"}}}}}}},
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_datetime_is_a_moment_a_day_or_an_interval() {
        let second = 1_000_000;
        assert_eq!(moment_or_span("1970-01-01T00:00:01Z").unwrap(), (second, second));
        assert_eq!(moment_or_span("1970-01-01").unwrap(), (0, 86_400 * second - 1));
        assert_eq!(moment_or_span("../1970-01-01T00:00:01Z").unwrap(), (i64::MIN, second));
        assert_eq!(moment_or_span("1970-01-01T00:00:01Z/").unwrap(), (second, i64::MAX));
        for wrong in ["", "..", "../..", "/", "soon", "1971-01-01/1970-01-01"] {
            assert!(moment_or_span(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_box_over_the_antimeridian_is_two() {
        let lonlat = Named { crs: Crs::LonLat, y_first: false };
        assert_eq!(boxes("170,-10,-170,10", lonlat).unwrap().len(), 2);
        assert_eq!(boxes("1,2,3,4,5,6", lonlat).unwrap()[0], Extent { min_x: 1.0, min_y: 2.0, max_x: 4.0, max_y: 5.0 });
        assert_eq!(boxes("1,2,3,4", Named { y_first: true, ..lonlat }).unwrap()[0].min_x, 2.0);
        for wrong in ["", "1,2,3", "1,2,x,4", "0,5,1,4", "1,2,NaN,4"] {
            assert!(boxes(wrong, lonlat).is_err(), "{wrong}");
        }
    }
}
