//! The Esri FeatureServer REST API, from Esri's published reference
//! (<https://developers.arcgis.com/rest/services-reference/enterprise/feature-service/>) and the
//! answers of its public sample server: the catalogue, a service and its layers, `query`,
//! `applyEdits` and the older edit calls, attachments and tokens. Replicas are in
//! [`crate::replica`].

use rustgis_data::esrijson::{self, EsriType};
use rustgis_data::esripbf_write::{self as pbf, Grid, Head, OutField, OutValue, Writer as PbfWriter};
use rustgis_data::loss::LossCode;
use rustgis_data::raster::{Crs, Reprojection};
use rustgis_data::{Geometry, GeometryType};
use rustgis_geom::{Coord, Extent};
use serde_json::{Map as Object, Value as Json, json};

use crate::auth::{Access, Refused};
use crate::http::{Request, Response, encode};
use crate::search::{self, Area, Filter, Relation, Sum};
use crate::server::{Asked, Server};
use crate::world::{Said, Served, out_json, read_global_id};
use crate::writer::{Batch, Done, File, Key, LayerDone, LayerEdits, Outcome};

/// The ArcGIS Enterprise release whose answers these follow.
pub const VERSION: f64 = 10.91;
/// Features a query answers with unless it asks for fewer.
pub const PAGE: usize = 2000;
/// Most features a query may ask for with `resultType`.
const STANDARD_PAGE: usize = 32_000;
const TILE_PAGE: usize = 8_000;
/// Largest answer of features: past it the client is told to ask for fewer.
const MAX_ANSWER: usize = 128 << 20;
/// Most edits in one request.
const MAX_EDITS: usize = 50_000;

/// An answer that isn't what was asked for, as Esri's servers give one: with status 200, and the
/// code in the body.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub code: u16,
    pub message: String,
    pub details: Vec<String>,
}

impl Error {
    pub fn new(code: u16, message: &str) -> Error {
        Error { code, message: message.into(), details: Vec::new() }
    }

    /// Something in the request that can't be done, said.
    pub fn bad(detail: impl Into<String>) -> Error {
        Error { code: 400, message: "Unable to complete operation.".into(), details: vec![detail.into()] }
    }

    fn body(&self) -> Json {
        json!({"error": {"code": self.code, "message": self.message, "details": self.details}})
    }
}

impl From<String> for Error {
    fn from(detail: String) -> Error {
        Error::bad(detail)
    }
}

/// A failure of the server's own: said in its log, not to the client.
pub fn internal(e: String) -> Error {
    eprintln!("rustgis-server: {e}");
    Error::new(500, "The server failed to complete the request.")
}

pub type Answer = Result<Response, Error>;

/// Says losses with an answer: in a header, by code, for any client that looks.
pub fn with_losses(mut r: Response, losses: &[Said]) -> Response {
    if !losses.is_empty() {
        let codes: Vec<&str> = losses.iter().map(|l| l.code.spec().id).collect();
        r.headers.push(("X-RustGIS-Loss", codes.join(", ")));
    }
    r
}

pub fn losses_json(losses: &[Said]) -> Json {
    losses.iter().map(|l| json!({"code": l.code.spec().id, "message": l.text})).collect()
}

/// Answers a request under `/arcgis`.
pub fn answer(server: &Server, r: &Request, path: &[&str]) -> Response {
    let answer = route(server, r, path).unwrap_or_else(|e| Response::json(&e.body()));
    match r.param("f") {
        // Pretty JSON, for people.
        Some("pjson") if answer.content_type.starts_with("application/json") => {
            let pretty = serde_json::from_slice::<Json>(&answer.body).ok().and_then(|v| serde_json::to_string_pretty(&v).ok());
            Response { body: pretty.map_or(answer.body, String::into_bytes), ..answer }
        }
        _ => answer,
    }
}

fn route(server: &Server, r: &Request, path: &[&str]) -> Answer {
    match path {
        ["tokens"] | ["tokens", "generateToken"] => return token(server, r),
        ["rest", "info"] => return Ok(info(server, r)),
        _ => {}
    }
    let caller = server.auth.caller(r).map_err(refused)?;
    let asked = Asked::new(server, r, caller);
    match path {
        ["rest"] | ["rest", "services"] => Ok(Response::json(&json!({
            "currentVersion": VERSION, "folders": [], "services": [{"name": server.name, "type": "FeatureServer"}],
        }))),
        ["rest", "services", name, "FeatureServer", rest @ ..] if *name == server.name => {
            if (0..asked.world.layers.len()).all(|at| asked.access(at) == Access::None) {
                return Err(shut(&asked));
            }
            service(&asked, rest)
        }
        ["rest", "services", ..] => Err(Error::new(404, "Service not found")),
        _ => Err(Error::new(404, "Not found")),
    }
}

/// No access: a token is needed, or this one isn't enough.
pub fn shut(asked: &Asked) -> Error {
    if asked.caller.is_anonymous() {
        Error::new(499, "Token Required")
    } else {
        Error::new(403, "You do not have permissions to access this resource or perform this operation.")
    }
}

fn refused(why: Refused) -> Error {
    match why {
        Refused::Token => Error::new(498, "Invalid Token"),
        Refused::Password => Error::new(401, "You are not authorized to access this information"),
        Refused::Wait => Error::new(429, "Too many wrong passwords: try again in a minute"),
        Refused::Failed(e) => internal(e),
    }
}

fn info(server: &Server, r: &Request) -> Response {
    let base = r.base(server.trust_proxy);
    Response::json(&json!({
        "currentVersion": VERSION, "fullVersion": "10.9.1", "soapUrl": null, "secureSoapUrl": null,
        "authInfo": {"isTokenBasedSecurity": true, "tokenServicesUrl": format!("{base}/arcgis/tokens/generateToken"), "shortLivedTokenValidity": 60},
    }))
}

fn token(server: &Server, r: &Request) -> Answer {
    // A password in an address ends up in logs and histories.
    if r.method != "POST" || r.query.iter().any(|(k, _)| k.eq_ignore_ascii_case("password")) {
        return Err(Error::new(405, "Send username and password in the body of a POST"));
    }
    let (Some(name), Some(password)) = (r.param("username"), r.param("password")) else {
        return Err(Error::bad("username and password are required"));
    };
    let minutes = r.param("expiration").and_then(|m| m.trim().parse().ok()).unwrap_or(60);
    let (token, expires) = server.auth.token(name, password, minutes).map_err(refused)?;
    let ssl = r.base(server.trust_proxy).starts_with("https:");
    Ok(Response::json(&json!({"token": token, "expires": expires, "ssl": ssl})).with("Cache-Control", "no-store"))
}

fn capabilities(access: Access) -> &'static str {
    if access == Access::Edit { "Query,Create,Update,Delete,Uploads,Editing,Sync,ChangeTracking" } else { "Query,Sync,ChangeTracking" }
}

fn service(asked: &Asked, path: &[&str]) -> Answer {
    match path {
        [] => Ok(Response::json(&service_info(asked))),
        ["layers"] => {
            let layers: Vec<Json> = asked.readable().map(|l| layer_info(asked, l)).collect();
            Ok(Response::json(&json!({"layers": layers, "tables": []})))
        }
        ["query"] => service_query(asked),
        ["applyEdits"] => apply_service_edits(asked),
        ["uploads", "upload"] => upload(asked),
        ["createReplica" | "synchronizeReplica" | "unRegisterReplica" | "extractChanges" | "replicas", ..] => {
            crate::replica::route(asked, path)
        }
        ["info", ..] => Err(Error::new(404, "Not found")),
        [at, rest @ ..] => {
            let layer = asked.layer(at)?;
            match rest {
                [] => Ok(Response::json(&layer_info(asked, &layer))),
                ["query"] => query(asked, &layer),
                ["applyEdits"] => apply_layer_edits(asked, &layer),
                ["addFeatures"] => old_edits(asked, &layer, "addResults"),
                ["updateFeatures"] => old_edits(asked, &layer, "updateResults"),
                ["deleteFeatures"] => delete_features(asked, &layer),
                ["queryAttachments"] => query_attachments(asked, &layer),
                ["queryRelatedRecords"] => Err(Error::bad("the layer has no relationships")),
                [oid] => {
                    let row = row_of(&layer, oid)?;
                    let feature = Shape::own(&layer).json_feature(&layer, row, &all_fields(&layer), true, &mut Vec::new());
                    Ok(Response::json(&json!({"feature": feature})))
                }
                [oid, rest @ ..] => {
                    let row = row_of(&layer, oid)?;
                    attachments(asked, &layer, row, rest)
                }
            }
        }
    }
}

fn row_of(layer: &Served, oid: &str) -> Result<usize, Error> {
    let not = || Error::new(404, "Feature not found");
    oid.parse::<i64>().ok().and_then(|oid| layer.row_of(oid)).ok_or_else(not)
}

fn geometry_name(l: &Served) -> Option<&'static str> {
    esrijson::geometry_type_name(l.data.geometry_type, l.multipoint)
}

fn units(crs: Crs) -> &'static str {
    if crs.is_geographic() { "esriDecimalDegrees" } else { "esriMeters" }
}

fn service_info(asked: &Asked) -> Json {
    let readable: Vec<_> = asked.readable().collect();
    // One system for the service's own extent: the layers', when they share one.
    let crs = match readable.first().map(|l| l.crs()) {
        Some(first) if readable.iter().all(|l| l.crs() == first) => first,
        _ => Crs::LonLat,
    };
    let extent = readable
        .iter()
        .map(|l| l.crs().to(crs).map(|to| if l.extent.is_empty() { l.extent } else { to.extent(&l.extent) }).unwrap_or_default())
        .filter(|e| !e.is_empty())
        .fold(Extent::default(), |all, e| all.union(&e));
    let extent = esrijson::write_extent(&extent, crs);
    let most = readable.iter().map(|l| asked.access(l.at)).max().unwrap_or(Access::Read);
    let layers: Vec<Json> = readable
        .iter()
        .map(|l| {
            json!({
                "id": l.at, "name": l.name, "parentLayerId": -1, "defaultVisibility": l.visible, "subLayerIds": null,
                "minScale": 0, "maxScale": 0, "type": "Feature Layer", "geometryType": geometry_name(l),
            })
        })
        .collect();
    json!({
        "currentVersion": VERSION,
        "serviceDescription": format!("{}, served by RustGIS", asked.world.title),
        "hasVersionedData": false, "hasArchivedData": false, "hasBranchVersionedData": false,
        "supportsDisconnectedEditing": false, "supportsDatumTransformation": true, "supportsReturnServiceEditsOption": false,
        "returnServiceEditsHaveSR": false, "supportsQueryDataElements": false, "datesInUnknownTimezone": false,
        "supportsRelationshipsResource": false, "syncEnabled": true,
        "syncCapabilities": {
            "supportsRegisteringExistingData": false, "supportsSyncDirectionControl": true, "supportsPerLayerSync": true,
            "supportsPerReplicaSync": true, "supportsRollbackOnFailure": true, "supportsAsync": false,
            "supportsAttachmentsSyncDirection": true, "supportsSyncModelNone": true,
        },
        // The offline databases Field Maps downloads are Esri's own format, which this doesn't write.
        "supportedExportFormats": "",
        "extractChangesCapabilities": {
            "supportsReturnIdsOnly": true, "supportsReturnExtentOnly": false, "supportsReturnAttachments": false,
            "supportsLayerQueries": false, "supportsGeometry": false, "supportsFeatureReturn": true,
        },
        "supportedQueryFormats": "JSON", "maxRecordCount": PAGE, "maxRecordCountFactor": 1,
        "capabilities": capabilities(most), "description": "", "copyrightText": "",
        "spatialReference": esrijson::spatial_reference(crs), "initialExtent": extent, "fullExtent": extent,
        "allowGeometryUpdates": true, "allowTrueCurvesUpdates": false, "onlyAllowTrueCurveUpdatesByTrueCurveClients": true,
        "supportsApplyEditsWithGlobalIds": true, "supportsTrueCurve": false,
        "units": units(crs), "documentInfo": {"Title": asked.world.title},
        "layers": layers, "tables": [], "enableZDefaults": false, "zDefault": null,
    })
}

/// A field as a layer or an answer describes it; `whole` adds what only a layer says.
fn field_info(l: &Served, field: usize, whole: bool) -> Json {
    let Some(f) = l.data.fields.get(field) else { return Json::Null };
    let ty = l.types.get(field).copied().unwrap_or(EsriType::String);
    let mut out = json!({"name": f.name, "alias": f.display(), "type": ty.name()});
    if let Some(o) = out.as_object_mut() {
        match ty {
            EsriType::String => drop(o.insert("length".into(), json!(l.lengths.get(field)))),
            EsriType::Date => drop(o.insert("length".into(), json!(8))),
            EsriType::GlobalId => drop(o.insert("length".into(), json!(38))),
            _ => {}
        }
        let own = l.is_own(field);
        o.insert("domain".into(), l.domain(field));
        if whole {
            o.insert("editable".into(), json!(!own));
            o.insert("nullable".into(), json!(field != l.own.oid && field != l.own.gid));
            o.insert("defaultValue".into(), Json::Null);
            o.insert("modelName".into(), json!(f.name));
        }
    }
    out
}

fn all_fields(l: &Served) -> Vec<usize> {
    (0..l.data.fields.len()).collect()
}

fn layer_info(asked: &Asked, l: &Served) -> Json {
    let name = |f: usize| l.field_name(f);
    let fields: Vec<Json> = all_fields(l).into_iter().map(|f| field_info(l, f, true)).collect();
    // The first text field of the layer's own, else the object id.
    let shown = (0..l.own.oid).find(|&f| l.types.get(f) == Some(&EsriType::String)).unwrap_or(l.own.oid);
    let tool = match l.data.geometry_type {
        GeometryType::Polyline => "esriFeatureEditToolLine",
        GeometryType::Polygon => "esriFeatureEditToolPolygon",
        _ => "esriFeatureEditToolPoint",
    };
    let template = |name: &str, description: &str, defaults: Object<String, Json>| json!({"name": name, "description": description, "prototype": {"attributes": defaults}, "drawingTool": tool});
    let mut templates: Vec<Json> = l
        .templates
        .iter()
        .map(|t| {
            template(
                &t.name,
                &t.description,
                t.defaults.iter().map(|(k, v)| (k.clone(), out_json(&crate::world::out_value(v.view())))).collect(),
            )
        })
        .collect();
    if templates.is_empty() {
        templates.push(template(&l.name, "", Object::new()));
    }
    let description = l.losses.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
    let mut out = json!({
        "currentVersion": VERSION, "id": l.at, "name": l.name, "type": "Feature Layer", "parentLayer": null,
        "displayField": name(shown), "description": description, "copyrightText": "", "defaultVisibility": l.visible,
        "editFieldsInfo": {
            "creationDateField": name(l.own.created), "creatorField": name(l.own.creator),
            "editDateField": name(l.own.edited), "editorField": name(l.own.editor),
        },
        "ownershipBasedAccessControlForFeatures": null, "syncCanReturnChanges": true, "relationships": [],
        "isDataVersioned": false, "isDataArchived": false, "isDataBranchVersioned": false, "isCoGoEnabled": false,
        "supportsRollbackOnFailureParameter": true, "supportsStatistics": true, "supportsAdvancedQueries": true,
        "supportsValidateSQL": false, "supportsCoordinatesQuantization": true, "supportsQuantizationEditMode": true,
        "supportsCalculate": false, "supportsASyncCalculate": false, "supportsDatumTransformation": true,
        "advancedQueryCapabilities": {
            "supportsPagination": true, "supportsTrueCurve": false, "supportsQueryWithDistance": false,
            "supportsReturningQueryExtent": true, "supportsStatistics": true, "supportsPercentileStatistics": false,
            "supportsHavingClause": false, "supportsOrderBy": true, "supportsDistinct": true, "supportsCountDistinct": true,
            "supportsPaginationOnAggregatedQueries": true, "supportsQueryAttachments": true,
            "supportsQueryAttachmentsWithReturnUrl": false, "supportsQueryWithResultType": true,
            "supportsReturningGeometryCentroid": false, "supportsSqlExpression": false,
            "supportsQueryWithDatumTransformation": false, "supportsLod": false, "supportsQueryWithLodSR": false,
        },
        "advancedEditingCapabilities": {"supportedSqlFormatsInCalculate": [], "supportsAsyncApplyEdits": false},
    });
    let mut shape = json!({
        "geometryType": geometry_name(l), "geometryField": {"name": "Shape", "type": "esriFieldTypeGeometry", "alias": "Shape", "domain": null, "editable": true, "nullable": false, "defaultValue": null, "modelName": "Shape"},
        "minScale": 0, "maxScale": 0, "canScaleSymbols": false,
        "sourceSpatialReference": esrijson::spatial_reference(l.crs()),
        "extent": esrijson::write_extent(&l.extent, l.crs()), "drawingInfo": l.drawing,
        "hasM": false, "hasZ": false, "allowGeometryUpdates": true, "allowTrueCurvesUpdates": false,
        "onlyAllowTrueCurveUpdatesByTrueCurveClients": true, "hasAttachments": true, "supportsAttachmentsByUploadId": true,
        "supportsApplyEditsWithGlobalIds": true, "htmlPopupType": "esriServerHTMLPopupTypeAsHTMLText",
        "objectIdField": name(l.own.oid), "globalIdField": name(l.own.gid), "typeIdField": "", "subtypeField": "",
        "fields": fields,
        "indexes": [{"name": "PK_OBJECTID", "fields": name(l.own.oid), "isAscending": true, "isUnique": true, "description": ""}],
        "types": [], "templates": templates,
    });
    let more = json!({
        "datesInUnknownTimezone": false, "dateFieldsTimeReference": {"timeZone": "UTC", "respectsDaylightSaving": false},
        "maxRecordCount": PAGE, "standardMaxRecordCount": STANDARD_PAGE, "tileMaxRecordCount": TILE_PAGE,
        "standardMaxRecordCountNoGeometry": STANDARD_PAGE, "maxRecordCountFactor": 1,
        "supportedQueryFormats": "JSON, geoJSON, PBF", "supportedExportFormats": "", "hasStaticData": false,
        "capabilities": capabilities(asked.access(l.at)), "useStandardizedQueries": true,
        "supportedSpatialRelationships": ["esriSpatialRelIntersects", "esriSpatialRelContains", "esriSpatialRelEnvelopeIntersects", "esriSpatialRelIndexIntersects", "esriSpatialRelWithin"],
        "editingInfo": {"lastEditDate": l.edited_at, "schemaLastEditDate": 0, "dataLastEditDate": l.edited_at},
        "serverGens": {"minServerGen": 0, "serverGen": asked.world.generation},
    });
    // Three objects only because the macro takes so many entries.
    if let (Some(o), Some(shape), Json::Object(more)) = (out.as_object_mut(), shape.as_object_mut(), more) {
        o.append(shape);
        o.extend(more);
    }
    out
}

/// What a query asks of rows, whatever it answers with.
pub fn filter_of(r: &Request, l: &Served) -> Result<Filter, Error> {
    for unsupported in
        ["having", "time", "historicMoment", "gdbVersion", "distance", "relationParam", "fullText", "multipatchOption", "sqlFormat"]
    {
        let given = r.param(unsupported).filter(|v| !matches!(v.to_ascii_lowercase().as_str(), "none" | "standard" | "0" | "xyfootprint"));
        // Left out unsaid, any of these would answer with other rows than were asked for.
        if given.is_some() && !matches!(unsupported, "gdbVersion" | "multipatchOption" | "sqlFormat") {
            return Err(Error::bad(format!("'{unsupported}' isn't supported")));
        }
    }
    let clause = r.param("where").map(|w| search::clause(w, &l.data)).transpose().map_err(|e| Error::bad(format!("where: {e}")))?.flatten();
    let ids = r.param("objectIds").map(ids_list).transpose()?;
    let area = r.param("geometry").map(|text| area_of(r, l, text)).transpose()?.flatten();
    Ok(Filter { clause, area, ids })
}

fn ids_list(text: &str) -> Result<Vec<i64>, Error> {
    let bare = text.trim().trim_start_matches('[').trim_end_matches(']');
    let each = bare.split(',').map(str::trim).filter(|t| !t.is_empty());
    each.map(|t| t.parse().map_err(|_| Error::bad(format!("objectIds: '{t}' isn't an object id")))).collect()
}

fn area_of(r: &Request, l: &Served, text: &str) -> Result<Option<Area>, Error> {
    let text = text.trim();
    let bad = |e: String| Error::bad(format!("geometry: {e}"));
    let read = if text.starts_with('{') {
        let v: Json = serde_json::from_str(text).map_err(|e| bad(format!("it isn't JSON ({e})")))?;
        esrijson::read_geometry(&v).map_err(bad)?
    } else {
        // The short forms: `x,y` and `xmin,ymin,xmax,ymax`.
        let n: Result<Vec<f64>, _> = text.split(',').map(|n| n.trim().parse::<f64>()).collect();
        let v = match n.as_deref() {
            Ok([x, y]) => json!({"x": x, "y": y}),
            Ok([a, b, c, d]) => json!({"xmin": a, "ymin": b, "xmax": c, "ymax": d}),
            _ => return Err(bad("it is JSON, x,y or xmin,ymin,xmax,ymax".into())),
        };
        esrijson::read_geometry(&v).map_err(bad)?
    };
    let Some(read) = read else { return Ok(None) };
    let given =
        r.param("inSR").map(|s| esrijson::read_spatial_reference(&json!(s))).transpose().map_err(|e| Error::bad(format!("inSR: {e}")))?;
    let crs = read.crs.or(given).unwrap_or(l.crs());
    let relation = match r.param("spatialRel").unwrap_or("esriSpatialRelIntersects") {
        "esriSpatialRelIntersects" => Relation::Intersects,
        "esriSpatialRelEnvelopeIntersects" | "esriSpatialRelIndexIntersects" => Relation::Boxes,
        "esriSpatialRelContains" => Relation::Contains,
        "esriSpatialRelWithin" => Relation::Within,
        other => return Err(Error::bad(format!("the spatial relationship {other} isn't supported"))),
    };
    Area::new(l, read.geometry, crs, relation).map(Some).map_err(bad)
}

/// How geometries leave the server: in which system, and on which grid if one was asked for.
struct Shape {
    crs: Crs,
    to: Option<Reprojection>,
    grid: Option<Grid>,
    digits: Option<i32>,
}

impl Shape {
    fn own(l: &Served) -> Shape {
        Shape { crs: l.crs(), to: None, grid: None, digits: None }
    }

    fn asked(r: &Request, l: &Served, default: Crs) -> Result<Shape, Error> {
        let named = r
            .param("outSR")
            .map(|s| esrijson::read_spatial_reference(&json!(s)))
            .transpose()
            .map_err(|e| Error::bad(format!("outSR: {e}")))?;
        let crs = named.unwrap_or(default);
        let to = if crs == l.crs() { None } else { Some(l.crs().to(crs).map_err(|e| Error::bad(format!("outSR: {e}")))?) };
        let mut shape = Shape { crs, to, grid: None, digits: None };
        shape.digits = r.param("geometryPrecision").and_then(|d| d.trim().parse().ok()).filter(|d| (0..=15).contains(d));
        if let Some(text) = r.param("quantizationParameters") {
            let q: Json = serde_json::from_str(text).map_err(|e| Error::bad(format!("quantizationParameters: {e}")))?;
            let lower_left = q.get("originPosition").and_then(Json::as_str) == Some("lowerLeft");
            let step = q.get("tolerance").and_then(Json::as_f64).filter(|t| t.is_finite() && *t > 0.0);
            let given = q.get("extent").filter(|e| e.is_object());
            let extent = match given
                .map(esrijson::read_geometry)
                .transpose()
                .map_err(|e| Error::bad(format!("quantizationParameters: {e}")))?
                .flatten()
            {
                Some(e) => {
                    let from = e.crs.unwrap_or(crs);
                    from.to(crs).map(|to| to.extent(&e.geometry.extent())).map_err(Error::bad)?
                }
                None => shape.extent(&l.extent),
            };
            if let Some(step) = step {
                let e = if extent.is_empty() { Extent { min_x: 0.0, min_y: 0.0, max_x: 0.0, max_y: 0.0 } } else { extent };
                shape.grid = Some(Grid { left: e.min_x, top: if lower_left { e.min_y } else { e.max_y }, step, lower_left });
            }
        }
        Ok(shape)
    }

    fn extent(&self, e: &Extent) -> Extent {
        match &self.to {
            Some(to) if !e.is_empty() => to.extent(e),
            _ => *e,
        }
    }

    /// A row's geometry in the answer's system; `None` where there is none, or a place it can't
    /// be given in that system, which is said.
    fn geometry(&self, l: &Served, row: usize, unplaced: &mut Vec<Said>) -> Option<Geometry> {
        let g = l.data.features.geometry(row)?;
        let there = match &self.to {
            None => Some(g.clone()),
            Some(to) => to.whole_geometry(g),
        };
        let there = there.filter(Geometry::is_finite);
        if there.is_none() {
            lose(unplaced, LossCode::DroppedGeometry, "a feature has a place that can't be given in the coordinate system asked for");
        }
        there
    }

    fn json_geometry(&self, g: &Geometry, multipoint: bool, lost: &mut Vec<Said>) -> Json {
        let Some(grid) = self.grid else {
            let rounded = self.digits.map(|d| {
                let by = 10f64.powi(d);
                g.map_coords(&|c: Coord| Coord { x: (c.x * by).round() / by, y: (c.y * by).round() / by })
            });
            let (json, flat) = esrijson::write_geometry(rounded.as_ref().unwrap_or(g), multipoint);
            if flat > 0 {
                lose(lost, LossCode::DroppedRing, "a polygon ring has no area");
            }
            return json;
        };
        // On a grid: the first vertex of a part as its column and row, the rest as differences.
        let cell = |c: Coord| grid.cell(c).unwrap_or_default();
        let (mut json, _) = esrijson::write_geometry(g, multipoint);
        if let Geometry::Point(c) = g
            && !multipoint
        {
            let (x, y) = cell(*c);
            return json!({"x": x, "y": y});
        }
        let points = json.get("points").is_some();
        let least = if json.get("rings").is_some() { 4 } else { 2 };
        let on_grid = |part: &Json| -> Vec<Json> {
            let mut last: Option<(i64, i64)> = None;
            let mut out = Vec::new();
            for c in part.as_array().into_iter().flatten() {
                let n = |i: usize| c.get(i).and_then(Json::as_f64).unwrap_or(0.0);
                let at = cell(Coord { x: n(0), y: n(1) });
                match last {
                    Some(before) if before == at && !points => continue,
                    Some(before) => out.push(json!([at.0 - before.0, at.1 - before.1])),
                    None => out.push(json!([at.0, at.1])),
                }
                last = Some(at);
            }
            out
        };
        if let Some(o) = json.as_object_mut() {
            for (key, v) in o.iter_mut() {
                *v = if key == "points" {
                    Json::Array(on_grid(v))
                } else {
                    v.as_array().into_iter().flatten().map(&on_grid).filter(|p| p.len() >= least).map(Json::Array).collect()
                };
            }
        }
        json
    }

    fn json_feature(&self, l: &Served, row: usize, fields: &[usize], geometry: bool, lost: &mut Vec<Said>) -> Json {
        let attributes: Object<String, Json> = fields.iter().map(|&f| (l.field_name(f).to_string(), out_json(&l.out(row, f)))).collect();
        let mut out = Object::new();
        out.insert("attributes".into(), Json::Object(attributes));
        if geometry {
            let g = self.geometry(l, row, lost);
            out.insert("geometry".into(), g.map_or(Json::Null, |g| self.json_geometry(&g, l.multipoint, lost)));
        }
        Json::Object(out)
    }

    fn transform(&self) -> Option<Json> {
        let g = self.grid?;
        let origin = if g.lower_left { "lowerLeft" } else { "upperLeft" };
        Some(json!({"originPosition": origin, "scale": [g.step, g.step], "translate": [g.left, g.top]}))
    }
}

/// Counts a loss once per kind.
pub fn lose(lost: &mut Vec<Said>, code: LossCode, text: &str) {
    if !lost.iter().any(|l| l.code == code) {
        lost.push(Said { code, text: text.into() });
    }
}

/// An Esri feature of a row as it is held, for a replica.
pub fn feature_json(l: &Served, row: usize, lost: &mut Vec<Said>) -> Json {
    Shape::own(l).json_feature(l, row, &all_fields(l), true, lost)
}

fn fields_asked(r: &Request, l: &Served) -> Result<Vec<usize>, Error> {
    match r.param("outFields").map(str::trim) {
        Some("*") => Ok(all_fields(l)),
        // Esri answers with the object id alone where none are named.
        None => Ok(vec![l.own.oid]),
        Some(names) => {
            let mut out = Vec::new();
            for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                if name == "*" {
                    return Ok(all_fields(l));
                }
                let f = search::field(&l.data, name).map_err(|e| Error::bad(format!("outFields: {e}")))?;
                if !out.contains(&f) {
                    out.push(f);
                }
            }
            Ok(out)
        }
    }
}

fn number(r: &Request, name: &str) -> Result<Option<usize>, Error> {
    r.param(name).map(|v| v.trim().parse().map_err(|_| Error::bad(format!("{name}: '{v}' isn't a whole number")))).transpose()
}

/// Where a page starts, how long it is, and whether rows are left after it.
fn page_of(r: &Request, all: usize, most: usize) -> Result<(usize, usize, bool), Error> {
    let start = number(r, "resultOffset")?.unwrap_or(0).min(all);
    let asked = number(r, "resultRecordCount")?.filter(|&n| n > 0);
    // Object ids asked for by name all come, as Esri's own does, up to the page's limit.
    let length = asked.unwrap_or(most).min(most).min(all - start);
    Ok((start, length, start + length < all))
}

fn pbf_response(bytes: Vec<u8>) -> Response {
    Response::new(200, "application/x-protobuf", bytes)
}

fn query(asked: &Asked, l: &Served) -> Answer {
    let r = asked.request;
    let format = r.param("f").unwrap_or("json").to_ascii_lowercase();
    if !matches!(format.as_str(), "json" | "pjson" | "geojson" | "pbf") {
        return Err(Error::bad(format!("the format '{format}' isn't supported: ask for json, geojson or pbf")));
    }
    let filter = filter_of(r, l)?;
    let mut rows = search::rows(l, &filter);
    let oid_name = l.field_name(l.own.oid);
    if let Some(text) = r.param("outStatistics") {
        return statistics(r, l, &rows, text, &format);
    }
    if r.flag("returnDistinctValues") && !r.flag("returnIdsOnly") {
        return distinct(r, l, &rows, &format);
    }
    let count = rows.len();
    if r.flag("returnExtentOnly") {
        let shape = Shape::asked(r, l, l.crs())?;
        let extent = shape.extent(&search::extent(l, &rows));
        return Ok(match format.as_str() {
            "pbf" => pbf_response(pbf::extent_and_count(&extent, shape.crs, count as u64)),
            _ => {
                let mut out = json!({"extent": esrijson::write_extent(&extent, shape.crs)});
                if r.flag("returnCountOnly")
                    && let Some(o) = out.as_object_mut()
                {
                    o.insert("count".into(), json!(count));
                }
                Response::json(&out)
            }
        });
    }
    if r.flag("returnCountOnly") {
        return Ok(match format.as_str() {
            "pbf" => pbf_response(pbf::count(count as u64)),
            "geojson" => {
                Response::json(&json!({"type": "FeatureCollection", "count": count, "properties": {"count": count}, "features": []}))
            }
            _ => Response::json(&json!({"count": count})),
        });
    }
    let order = r
        .param("orderByFields")
        .map(|t| search::order_by(t, |n| search::field(&l.data, n)))
        .transpose()
        .map_err(|e| Error::bad(format!("orderByFields: {e}")))?;
    search::sort(&l.data, &mut rows, &order.unwrap_or_default());
    if r.flag("returnIdsOnly") {
        let ids: Vec<i64> = rows.iter().map(|&row| l.oid(row)).collect();
        return Ok(match format.as_str() {
            "pbf" => pbf_response(pbf::object_ids(oid_name, &ids)),
            _ => Response::json(&json!({"objectIdFieldName": oid_name, "objectIds": if ids.is_empty() { Json::Null } else { json!(ids) }})),
        });
    }
    let most = match r.param("resultType") {
        Some("standard") => STANDARD_PAGE,
        Some("tile") => TILE_PAGE,
        _ => PAGE,
    };
    let (start, length, more) = page_of(r, count, most)?;
    let page = rows.get(start..start + length).unwrap_or_default();
    let fields = fields_asked(r, l)?;
    let geometry =
        r.param("returnGeometry").is_none_or(|g| !g.trim().eq_ignore_ascii_case("false")) && l.data.geometry_type != GeometryType::None;
    let mut lost = Vec::new();
    let too_large = || Error::bad(format!("the answer is larger than {} MB: ask for fewer features (resultRecordCount)", MAX_ANSWER >> 20));
    if format == "pbf" {
        let shape = Shape::asked(r, l, l.crs())?;
        let out_field = |&f: &usize| OutField {
            name: l.field_name(f).to_string(),
            alias: l.data.fields.get(f).map(|f| f.display().to_string()).unwrap_or_default(),
            ty: l.types.get(f).copied().unwrap_or(EsriType::String),
        };
        let mut w = PbfWriter::new(Head {
            object_id_field: oid_name.into(),
            global_id_field: l.field_name(l.own.gid).into(),
            geometry_type: l.data.geometry_type,
            multipoint: l.multipoint,
            crs: shape.crs,
            fields: fields.iter().map(out_field).collect(),
            exceeded_transfer_limit: more,
            grid: geometry.then(|| shape.grid.unwrap_or(Grid::fine(shape.crs))),
        });
        for &row in page {
            let values: Vec<OutValue> = fields.iter().map(|&f| l.out(row, f)).collect();
            let g = if geometry { shape.geometry(l, row, &mut lost) } else { None };
            w.feature(&values, g.as_ref());
            if w.size() > MAX_ANSWER {
                return Err(too_large());
            }
        }
        let (bytes, left) = w.finish();
        // Rings that vanish on a grid the client chose are what it asked for.
        if left.rings > 0 && shape.grid.is_none() {
            lose(&mut lost, LossCode::DroppedRing, "a polygon ring has no area");
        }
        if left.geometries > 0 {
            lose(&mut lost, LossCode::DroppedGeometry, "a feature has a place the answer's grid can't hold");
        }
        return Ok(with_losses(pbf_response(bytes), &lost));
    }
    // GeoJSON is in longitude/latitude unless a system is asked for.
    let is_geojson = format == "geojson";
    let shape = Shape::asked(r, l, if is_geojson { Crs::LonLat } else { l.crs() })?;
    let mut features = String::new();
    for &row in page {
        if !features.is_empty() {
            features.push(',');
        }
        let feature = if is_geojson {
            let properties: Object<String, Json> =
                fields.iter().map(|&f| (l.field_name(f).to_string(), out_json(&l.out(row, f)))).collect();
            let g = if geometry { shape.geometry(l, row, &mut lost) } else { None };
            json!({"type": "Feature", "id": l.oid(row), "geometry": g.map_or(Json::Null, |g| geojson(&g)), "properties": properties})
        } else {
            shape.json_feature(l, row, &fields, geometry, &mut lost)
        };
        features.push_str(&feature.to_string());
        if features.len() > MAX_ANSWER {
            return Err(too_large());
        }
    }
    let mut head = Object::new();
    if is_geojson {
        head.insert("type".into(), json!("FeatureCollection"));
        if shape.crs != Crs::LonLat {
            head.insert("crs".into(), json!({"type": "name", "properties": {"name": shape.crs.code()}}));
        }
        if more {
            head.insert("exceededTransferLimit".into(), json!(true));
            head.insert("properties".into(), json!({"exceededTransferLimit": true}));
        }
    } else {
        head.insert("objectIdFieldName".into(), json!(oid_name));
        head.insert("globalIdFieldName".into(), json!(l.field_name(l.own.gid)));
        if geometry {
            head.insert("geometryType".into(), json!(geometry_name(l)));
            head.insert("spatialReference".into(), esrijson::spatial_reference(shape.crs));
            if let Some(t) = shape.transform() {
                head.insert("transform".into(), t);
            }
        }
        head.insert("fields".into(), fields.iter().map(|&f| field_info(l, f, false)).collect());
        if more {
            head.insert("exceededTransferLimit".into(), json!(true));
        }
    }
    if !lost.is_empty() {
        head.insert("rustgisLosses".into(), losses_json(&lost));
    }
    let mut body = Json::Object(head).to_string();
    body.pop();
    body.push_str(",\"features\":[");
    body.push_str(&features);
    body.push_str("]}");
    let kind = if is_geojson { "application/geo+json; charset=utf-8" } else { "application/json; charset=utf-8" };
    Ok(with_losses(Response::new(200, kind, body), &lost))
}

/// A geometry as GeoJSON with its rings wound as RFC 7946 asks: outer ones counterclockwise.
pub fn geojson(g: &Geometry) -> Json {
    let Geometry::Polygon(polygons) = g else { return rustgis_data::io::geometry_to_geojson(g) };
    let wound = |(at, ring): (usize, &Vec<Coord>)| {
        let mut ring = ring.clone();
        if (rustgis_data::geometry::ring_area(&ring) > 0.0) != (at == 0) {
            ring.reverse();
        }
        ring
    };
    let polygons = polygons.iter().map(|rings| rings.iter().enumerate().map(wound).collect()).collect();
    rustgis_data::io::geometry_to_geojson(&Geometry::Polygon(polygons))
}

/// Rows made up by the server (statistics, distinct values) as an answer, a page of them.
fn made_up(r: &Request, l: &Served, columns: &[(String, String, EsriType, Json)], mut rows: Vec<Vec<OutValue>>, format: &str) -> Answer {
    let find = |n: &str| {
        let n = n.trim_matches('"');
        columns.iter().position(|c| c.0.eq_ignore_ascii_case(n)).ok_or_else(|| format!("there is no field '{n}' in the answer"))
    };
    let order =
        r.param("orderByFields").map(|t| search::order_by(t, find)).transpose().map_err(|e| Error::bad(format!("orderByFields: {e}")))?;
    let as_value = |v: Option<&OutValue>| match v {
        None | Some(OutValue::Null) => rustgis_data::Value::Null,
        Some(OutValue::Int(n)) => rustgis_data::Value::Int(*n),
        Some(OutValue::Double(n)) => rustgis_data::Value::Float(*n),
        Some(OutValue::Text(t)) => rustgis_data::Value::Text(t.clone()),
    };
    for &(column, down) in order.unwrap_or_default().iter().rev() {
        rows.sort_by(|a, b| {
            let o = rustgis_data::value::cmp_values(&as_value(a.get(column)), &as_value(b.get(column)));
            if down { o.reverse() } else { o }
        });
    }
    let (start, length, more) = page_of(r, rows.len(), STANDARD_PAGE)?;
    let page = rows.get(start..start + length).unwrap_or_default();
    if format == "pbf" {
        let mut w = PbfWriter::new(Head {
            object_id_field: l.field_name(l.own.oid).into(),
            global_id_field: String::new(),
            geometry_type: GeometryType::None,
            multipoint: false,
            crs: l.crs(),
            fields: columns.iter().map(|(name, alias, ty, _)| OutField { name: name.clone(), alias: alias.clone(), ty: *ty }).collect(),
            exceeded_transfer_limit: more,
            grid: None,
        });
        page.iter().for_each(|row| w.feature(row, None));
        return Ok(pbf_response(w.finish().0));
    }
    let attributes =
        |row: &Vec<OutValue>| -> Json { columns.iter().zip(row).map(|(c, v)| (c.0.clone(), out_json(v))).collect::<Object<_, _>>().into() };
    if format == "geojson" {
        let features: Vec<Json> =
            page.iter().map(|row| json!({"type": "Feature", "geometry": null, "properties": attributes(row)})).collect();
        return Ok(Response::json(&json!({"type": "FeatureCollection", "features": features, "exceededTransferLimit": more})));
    }
    let features: Vec<Json> = page.iter().map(|row| json!({"attributes": attributes(row)})).collect();
    let fields: Vec<&Json> = columns.iter().map(|c| &c.3).collect();
    let aliases: Object<String, Json> = columns.iter().map(|c| (c.0.clone(), json!(c.1))).collect();
    let mut out = json!({"displayFieldName": "", "fieldAliases": aliases, "fields": fields, "features": features});
    if more && let Some(o) = out.as_object_mut() {
        o.insert("exceededTransferLimit".into(), json!(true));
    }
    Ok(Response::json(&out))
}

fn column_of(l: &Served, f: usize) -> (String, String, EsriType, Json) {
    let alias = l.data.fields.get(f).map(|f| f.display().to_string()).unwrap_or_default();
    (l.field_name(f).to_string(), alias, l.types.get(f).copied().unwrap_or(EsriType::String), field_info(l, f, false))
}

fn statistics(r: &Request, l: &Served, rows: &[usize], text: &str, format: &str) -> Answer {
    let bad = |e: String| Error::bad(format!("outStatistics: {e}"));
    let asked: Vec<Json> = serde_json::from_str(text).map_err(|e| bad(e.to_string()))?;
    let groups: Vec<usize> = match r.param("groupByFieldsForStatistics") {
        Some(t) => t
            .split(',')
            .map(|n| search::field(&l.data, n))
            .collect::<Result<_, _>>()
            .map_err(|e| Error::bad(format!("groupByFieldsForStatistics: {e}")))?,
        None => Vec::new(),
    };
    let mut columns: Vec<_> = groups.iter().map(|&g| column_of(l, g)).collect();
    let mut wanted = Vec::new();
    for s in asked.iter().take(100) {
        let text = |k: &str| s.get(k).and_then(Json::as_str).map(str::trim).filter(|t| !t.is_empty());
        let what = Sum::read(text("statisticType").ok_or_else(|| bad("a statistic needs a statisticType".into()))?).map_err(bad)?;
        let on = text("onStatisticField").ok_or_else(|| bad("a statistic needs an onStatisticField".into()))?;
        // `count(1)` and `count(*)` count rows.
        let field = if what == Sum::Count && matches!(on, "1" | "*") { l.own.oid } else { search::field(&l.data, on).map_err(bad)? };
        let name = text("outStatisticFieldName").map_or_else(|| format!("{:?}_{on}", what).to_lowercase(), str::to_string);
        let ty = match what {
            Sum::Count => EsriType::Integer,
            Sum::Min | Sum::Max if l.types.get(field) != Some(&EsriType::Oid) => l.types.get(field).copied().unwrap_or(EsriType::Double),
            _ => EsriType::Double,
        };
        columns.push((name.clone(), name.clone(), ty, json!({"name": name, "alias": name, "type": ty.name()})));
        wanted.push((what, field));
    }
    made_up(r, l, &columns, search::summed(&l.data, rows, &groups, &wanted)?, format)
}

fn distinct(r: &Request, l: &Served, rows: &[usize], format: &str) -> Answer {
    let fields: Vec<usize> = fields_asked(r, l)?;
    let found = search::summed(&l.data, rows, &fields, &[])?;
    if r.flag("returnCountOnly") {
        return Ok(if format == "pbf" {
            pbf_response(pbf::count(found.len() as u64))
        } else {
            Response::json(&json!({"count": found.len()}))
        });
    }
    made_up(r, l, &fields.iter().map(|&f| column_of(l, f)).collect::<Vec<_>>(), found, format)
}

/// `query` on the service: each layer's features by a definition of its own.
fn service_query(asked: &Asked) -> Answer {
    let text = asked.request.param("layerDefs").ok_or_else(|| Error::bad("layerDefs is required"))?;
    let defs: Vec<(String, String, Option<String>)> = match serde_json::from_str::<Json>(text) {
        Ok(Json::Object(o)) => o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("1=1").to_string(), None)).collect(),
        Ok(Json::Array(a)) => a
            .iter()
            .map(|d| {
                let id = d.get("layerId").and_then(Json::as_u64).map(|n| n.to_string()).unwrap_or_default();
                (
                    id,
                    d.get("where").and_then(Json::as_str).unwrap_or("1=1").to_string(),
                    d.get("outFields").and_then(Json::as_str).map(String::from),
                )
            })
            .collect(),
        _ => text.split(';').filter_map(|d| d.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.to_string(), None)).collect(),
    };
    let mut layers = Vec::new();
    for (id, clause, fields) in defs.into_iter().take(asked.world.layers.len()) {
        let l = asked.layer(&id)?;
        let mut r = asked.request.clone();
        r.params.insert("where".into(), clause);
        r.params.insert("f".into(), "json".into());
        r.params.insert("outfields".into(), fields.or_else(|| r.param("outFields").map(String::from)).unwrap_or_else(|| "*".into()));
        let one = Asked { request: &r, ..asked.again() };
        let mut answer: Json = serde_json::from_slice(&query(&one, &l)?.body).map_err(|e| internal(e.to_string()))?;
        if let Some(o) = answer.as_object_mut() {
            o.insert("id".into(), json!(l.at));
        }
        layers.push(answer);
    }
    Ok(Response::json(&json!({"layers": layers})))
}

/// Refuses an edit the caller may not make.
pub fn may_edit(asked: &Asked, at: usize) -> Result<(), Error> {
    if asked.request.method != "POST" {
        return Err(Error::new(405, "Edits are made with POST"));
    }
    if asked.access(at) < Access::Edit { Err(shut(asked)) } else { Ok(()) }
}

fn list(text: Option<&str>, what: &str) -> Result<Vec<Json>, Error> {
    let Some(text) = text else { return Ok(Vec::new()) };
    match serde_json::from_str(text) {
        Ok(Json::Array(a)) if a.len() <= MAX_EDITS => Ok(a),
        Ok(Json::Array(_)) => Err(Error::bad(format!("{what}: at most {MAX_EDITS} edits in one request"))),
        Ok(one @ Json::Object(_)) => Ok(vec![one]),
        Ok(Json::Null) => Ok(Vec::new()),
        _ => Err(Error::bad(format!("{what} is a JSON array of features"))),
    }
}

/// Features to delete: a list of ids, as text or JSON.
pub fn keys(v: &Json, what: &str) -> Result<Vec<Key>, Error> {
    let of = |v: &Json| -> Option<Key> {
        match v {
            Json::Number(n) => n.as_i64().map(Key::Oid),
            Json::String(s) => s.trim().parse().ok().map(Key::Oid).or_else(|| read_global_id(s).map(Key::Gid)),
            _ => None,
        }
    };
    let bad = || Error::bad(format!("{what} is a list of object ids or global ids"));
    let found: Option<Vec<Key>> = match v {
        Json::Null => return Ok(Vec::new()),
        Json::Array(a) => a.iter().map(of).collect(),
        Json::String(s) if s.trim().starts_with('[') => {
            return keys(&serde_json::from_str::<Json>(s).ok().filter(Json::is_array).ok_or_else(bad)?, what);
        }
        Json::String(s) => s.split(',').map(str::trim).filter(|t| !t.is_empty()).map(|t| of(&json!(t))).collect(),
        n => of(n).map(|k| vec![k]),
    };
    found.filter(|f| f.len() <= MAX_EDITS).ok_or_else(bad)
}

fn done_json(d: &Done, moment: Option<i64>) -> Json {
    let mut out =
        json!({"objectId": d.oid.unwrap_or(-1), "uniqueId": d.oid.unwrap_or(-1), "globalId": d.gid, "success": d.error.is_none()});
    if let Some(o) = out.as_object_mut() {
        if let Some((code, description)) = &d.error {
            o.insert("error".into(), json!({"code": code, "description": description}));
        }
        if let Some(moment) = moment {
            o.insert("editMoment".into(), json!(moment));
        }
    }
    out
}

pub fn results(list: &[Done], moment: Option<i64>) -> Json {
    list.iter().map(|d| done_json(d, moment)).collect()
}

/// Runs a batch, saying a failure of the server's own.
pub fn run(asked: &Asked, batch: Batch) -> Result<Outcome, Error> {
    asked.server.writer.run(move |w| w.apply(&batch)).and_then(|o| o).map_err(internal)
}

/// A layer's edits out of the pieces a request holds.
fn layer_edits(asked: &Asked, at: usize, part: &Json, by_gid: bool) -> Result<LayerEdits, Error> {
    let features = |k: &str| -> Result<Vec<Json>, Error> {
        match part.get(k) {
            None | Some(Json::Null) => Ok(Vec::new()),
            Some(Json::Array(a)) if a.len() <= MAX_EDITS => Ok(a.clone()),
            Some(Json::String(s)) => list(Some(s), k),
            _ => Err(Error::bad(format!("{k} is an array of at most {MAX_EDITS} features"))),
        }
    };
    let deletes = keys(part.get("deletes").unwrap_or(&Json::Null), "deletes")?;
    if deletes.iter().any(|k| matches!(k, Key::Gid(_)) != by_gid) {
        return Err(Error::bad(if by_gid {
            "with useGlobalIds, deletes are global ids"
        } else {
            "deletes are object ids, unless useGlobalIds is true"
        }));
    }
    let mut edits = LayerEdits { at, adds: features("adds")?, updates: features("updates")?, deletes, ..LayerEdits::default() };
    let attachments = match part.get("attachments") {
        Some(Json::String(s)) => serde_json::from_str(s).map_err(|e| Error::bad(format!("attachments: {e}")))?,
        other => other.cloned().unwrap_or(Json::Null),
    };
    let world = &asked.world;
    let layer = world.layer(at).ok_or_else(|| Error::bad("no such layer"))?;
    for a in attachments.get("adds").and_then(Json::as_array).into_iter().flatten() {
        let parent = a
            .get("parentGlobalId")
            .and_then(Json::as_str)
            .and_then(read_global_id)
            .ok_or_else(|| Error::bad("an attachment needs its feature's parentGlobalId"))?;
        edits.attach.push((Key::Gid(parent), file_of(asked, a)?));
    }
    let held = |gid: &str| -> Result<_, Error> {
        let gid = read_global_id(gid).ok_or_else(|| Error::bad("an attachment is named by its globalId"))?;
        let found = asked.server.auth.store().attachment_by_gid(layer.layer, &gid).map_err(internal)?;
        found.ok_or_else(|| Error::bad(format!("there is no attachment {gid}")))
    };
    for a in attachments.get("updates").and_then(Json::as_array).into_iter().flatten() {
        let at = held(a.get("globalId").and_then(Json::as_str).unwrap_or_default())?;
        edits.reattach.push((Key::Gid(at.parent), at.id, file_of(asked, a)?));
    }
    let gone = attachments.get("deletes").or_else(|| attachments.get("deleteIds"));
    for gid in gone.and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
        let at = held(gid)?;
        edits.detach.push((Key::Gid(at.parent), at.id));
    }
    Ok(edits)
}

/// An attachment in a JSON request: uploaded before, or in base 64.
fn file_of(asked: &Asked, a: &Json) -> Result<File, Error> {
    use base64::Engine as _;
    let text = |k: &str| a.get(k).and_then(Json::as_str).map(str::to_string);
    let gid = text("globalId").map(|g| read_global_id(&g).ok_or_else(|| Error::bad(format!("'{g}' isn't a global id")))).transpose()?;
    let uploaded = match text("uploadId") {
        Some(id) => Some(asked.server.take_upload(&id).ok_or_else(|| Error::bad(format!("there is no upload {id}")))?),
        None => None,
    };
    let bytes = match (uploaded.as_ref(), text("data")) {
        (Some(u), _) => u.bytes.clone(),
        (None, Some(data)) => {
            let data = data.rsplit_once("base64,").map_or(data.as_str(), |(_, d)| d);
            base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| Error::bad("an attachment's data isn't base 64"))?
        }
        _ => return Err(Error::bad("an attachment needs an uploadId or data")),
    };
    let from_upload = |f: fn(&crate::http::Upload) -> &String| uploaded.as_ref().map(|u| f(u).clone());
    Ok(File {
        gid,
        name: text("name").or_else(|| from_upload(|u| &u.file_name)).unwrap_or_else(|| "attachment".into()),
        content_type: text("contentType").or_else(|| from_upload(|u| &u.content_type)).unwrap_or_else(|| "application/octet-stream".into()),
        keywords: text("keywords").unwrap_or_default(),
        bytes,
    })
}

pub fn wants_rollback(r: &Request) -> bool {
    r.param("rollbackOnFailure").is_none_or(|v| !v.trim().eq_ignore_ascii_case("false"))
}

fn moment(asked: &Asked, o: &Outcome) -> Option<i64> {
    asked.request.flag("returnEditMoment").then_some(o.moment)
}

fn layer_done(d: &LayerDone, moment: Option<i64>) -> Json {
    let mut out = json!({
        "addResults": results(&d.adds, moment), "updateResults": results(&d.updates, moment), "deleteResults": results(&d.deletes, moment),
    });
    if !(d.attach.is_empty() && d.reattach.is_empty() && d.detach.is_empty())
        && let Some(o) = out.as_object_mut()
    {
        let of = |l: &[Done]| results(l, None);
        o.insert(
            "attachments".into(),
            json!({"addResults": of(&d.attach), "updateResults": of(&d.reattach), "deleteResults": of(&d.detach)}),
        );
    }
    out
}

fn batch(asked: &Asked, layers: Vec<LayerEdits>) -> Batch {
    let r = asked.request;
    Batch { layers, who: asked.caller.shown(), rollback: wants_rollback(r), by_gid: r.flag("useGlobalIds"), replica: None }
}

fn apply_layer_edits(asked: &Asked, l: &Served) -> Answer {
    may_edit(asked, l.at)?;
    let r = asked.request;
    let part = |k: &str| r.param(k).map_or(Json::Null, |v| json!(v));
    let parts = json!({"adds": part("adds"), "updates": part("updates"), "deletes": part("deletes"), "attachments": part("attachments")});
    let edits = layer_edits(asked, l.at, &parts, r.flag("useGlobalIds"))?;
    let outcome = run(asked, batch(asked, vec![edits]))?;
    let mut out = outcome.layers.first().map_or(Json::Null, |d| layer_done(d, moment(asked, &outcome)));
    say_losses(&mut out, &outcome.losses);
    Ok(with_losses(Response::json(&out), &outcome.losses))
}

fn say_losses(out: &mut Json, losses: &[Said]) {
    if !losses.is_empty()
        && let Some(o) = out.as_object_mut()
    {
        o.insert("rustgisLosses".into(), losses_json(losses));
    }
}

fn apply_service_edits(asked: &Asked) -> Answer {
    let r = asked.request;
    let given = list(r.param("edits"), "edits")?;
    let mut layers = Vec::new();
    for part in &given {
        let id = part
            .get("id")
            .and_then(|i| i.as_u64().or_else(|| i.as_str()?.parse().ok()))
            .ok_or_else(|| Error::bad("each of the edits needs its layer's id"))?;
        let l = asked.layer(&id.to_string())?;
        may_edit(asked, l.at)?;
        layers.push(layer_edits(asked, l.at, part, r.flag("useGlobalIds"))?);
    }
    let outcome = run(asked, batch(asked, layers))?;
    let out: Vec<Json> = outcome
        .layers
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let mut one = layer_done(d, moment(asked, &outcome));
            if let Some(o) = one.as_object_mut() {
                o.insert("id".into(), json!(d.at));
            }
            if i == 0 {
                say_losses(&mut one, &outcome.losses);
            }
            one
        })
        .collect();
    Ok(with_losses(Response::json(&json!(out)), &outcome.losses))
}

/// `addFeatures` and `updateFeatures`.
fn old_edits(asked: &Asked, l: &Served, key: &str) -> Answer {
    may_edit(asked, l.at)?;
    let features = list(asked.request.param("features"), "features")?;
    let mut edits = LayerEdits { at: l.at, ..LayerEdits::default() };
    if key == "addResults" {
        edits.adds = features
    } else {
        edits.updates = features
    }
    let outcome = run(asked, batch(asked, vec![edits]))?;
    let done = outcome.layers.first().map(|d| if key == "addResults" { &d.adds } else { &d.updates });
    let mut out = json!({key: results(done.map_or(&[][..], Vec::as_slice), moment(asked, &outcome))});
    say_losses(&mut out, &outcome.losses);
    Ok(with_losses(Response::json(&out), &outcome.losses))
}

fn delete_features(asked: &Asked, l: &Served) -> Answer {
    may_edit(asked, l.at)?;
    let r = asked.request;
    // Without saying which, nothing goes: not everything.
    if ["objectIds", "where", "geometry"].iter().all(|k| r.param(k).is_none()) {
        return Err(Error::bad("deleteFeatures needs objectIds, where or geometry"));
    }
    let ids = match r.param("objectIds") {
        // By name alone, each id is answered for, one that isn't there too.
        Some(t) if r.param("where").is_none() && r.param("geometry").is_none() => ids_list(t)?,
        _ => search::rows(l, &filter_of(r, l)?).into_iter().map(|row| l.oid(row)).collect(),
    };
    if ids.len() > MAX_EDITS {
        return Err(Error::bad(format!("that would delete {} features: at most {MAX_EDITS} in one request", ids.len())));
    }
    let edits = LayerEdits { at: l.at, deletes: ids.into_iter().map(Key::Oid).collect(), ..LayerEdits::default() };
    let outcome = run(asked, Batch { by_gid: false, ..batch(asked, vec![edits]) })?;
    let done = outcome.layers.first().map_or(&[][..], |d| d.deletes.as_slice());
    if r.param("returnDeleteResults").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return Ok(Response::json(&json!({"success": done.iter().all(|d| d.error.is_none())})));
    }
    Ok(Response::json(&json!({"deleteResults": results(done, moment(asked, &outcome))})))
}

fn attachment_json(a: &crate::store::Attachment) -> Json {
    json!({
        "id": a.id, "attachmentid": a.id, "globalId": a.gid, "parentGlobalId": a.parent, "parentObjectId": a.oid, "name": a.name, "att_name": a.name,
        "contentType": a.content_type, "content_type": a.content_type, "size": a.size, "data_size": a.size, "keywords": a.keywords,
    })
}

fn attachments(asked: &Asked, l: &Served, row: usize, path: &[&str]) -> Answer {
    let r = asked.request;
    let oid = l.oid(row);
    let one = |outcome: &Outcome, pick: fn(&LayerDone) -> &Vec<Done>| {
        outcome.layers.first().and_then(|d| pick(d).first()).map_or(Json::Null, |d| done_json(d, None))
    };
    let id = |text: Option<&str>| {
        text.and_then(|t| t.trim().parse::<i64>().ok()).ok_or_else(|| Error::bad("an attachment's id is a whole number"))
    };
    match path {
        ["attachments"] => {
            let held = asked.server.auth.store().attachments(l.layer, oid).map_err(internal)?;
            Ok(Response::json(&json!({"attachmentInfos": held.iter().map(attachment_json).collect::<Vec<_>>()})))
        }
        ["attachments", n] => {
            let found = asked.server.auth.store().attachment(l.layer, oid, id(Some(n))?).map_err(internal)?;
            let (a, bytes) = found.ok_or_else(|| Error::new(404, "Attachment not found"))?;
            // A file a client sent, on this server's own address: it is saved, never run or shown
            // as a page. An image or a PDF is shown.
            let shown = ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf"].contains(&a.content_type.as_str());
            let kind = if shown { a.content_type.as_str() } else { "application/octet-stream" };
            let way = if shown { "inline" } else { "attachment" };
            Ok(Response::new(200, kind, bytes)
                .with("Content-Disposition", format!("{way}; filename*=UTF-8''{}", encode(&a.name)))
                .with("Content-Security-Policy", "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:"))
        }
        ["addAttachment" | "updateAttachment"] => {
            may_edit(asked, l.at)?;
            let file = match r.uploads.iter().find(|u| u.name.eq_ignore_ascii_case("attachment")).or(r.uploads.first()) {
                Some(u) => u.clone(),
                None => {
                    let upload = r.param("uploadId").ok_or_else(|| {
                        Error::bad("an attachment is the file 'attachment' of a multipart/form-data body, or an uploadId")
                    })?;
                    asked.server.take_upload(upload).ok_or_else(|| Error::bad(format!("there is no upload {upload}")))?
                }
            };
            let gid =
                r.param("globalId").map(|g| read_global_id(g).ok_or_else(|| Error::bad(format!("'{g}' isn't a global id")))).transpose()?;
            let keywords = r.param("keywords").unwrap_or_default().to_string();
            let file = File { gid, name: file.file_name, content_type: file.content_type, keywords, bytes: file.bytes };
            let mut edits = LayerEdits { at: l.at, ..LayerEdits::default() };
            let adding = path == ["addAttachment"];
            if adding {
                edits.attach.push((Key::Oid(oid), file))
            } else {
                edits.reattach.push((Key::Oid(oid), id(r.param("attachmentId"))?, file))
            }
            let outcome = run(asked, batch(asked, vec![edits]))?;
            Ok(Response::json(&if adding {
                json!({"addAttachmentResult": one(&outcome, |d| &d.attach)})
            } else {
                json!({"updateAttachmentResult": one(&outcome, |d| &d.reattach)})
            }))
        }
        ["deleteAttachments"] => {
            may_edit(asked, l.at)?;
            let ids = ids_list(r.param("attachmentIds").ok_or_else(|| Error::bad("attachmentIds is required"))?)?;
            let edits = LayerEdits { at: l.at, detach: ids.into_iter().map(|i| (Key::Oid(oid), i)).collect(), ..LayerEdits::default() };
            let outcome = run(asked, batch(asked, vec![edits]))?;
            Ok(Response::json(&json!({"deleteAttachmentResults": results(outcome.layers.first().map_or(&[][..], |d| &d.detach), None)})))
        }
        _ => Err(Error::new(404, "Not found")),
    }
}

fn query_attachments(asked: &Asked, l: &Served) -> Answer {
    let r = asked.request;
    let mut filter = filter_of(r, l)?;
    if let Some(d) = r.param("definitionExpression") {
        filter.clause = search::clause(d, &l.data).map_err(|e| Error::bad(format!("definitionExpression: {e}")))?;
    }
    let rows = search::rows(l, &filter);
    let store = asked.server.auth.store();
    let mut by_row: std::collections::BTreeMap<i64, Vec<Json>> = std::collections::BTreeMap::new();
    for a in store.attachments_since(l.layer, -1, i64::MAX).map_err(internal)? {
        by_row.entry(a.oid).or_default().push(attachment_json(&a));
    }
    drop(store);
    let mut groups: Vec<Json> = Vec::new();
    for &row in &rows {
        if let Some(infos) = by_row.remove(&l.oid(row)) {
            groups.push(json!({"parentObjectId": l.oid(row), "parentGlobalId": l.gid(row), "attachmentInfos": infos}));
        }
    }
    let (start, length, more) = page_of(r, groups.len(), PAGE)?;
    let page = groups.get(start..start + length).unwrap_or_default();
    let mut out = json!({"fields": [field_info(l, l.own.oid, false), field_info(l, l.own.gid, false)], "attachmentGroups": page});
    if more && let Some(o) = out.as_object_mut() {
        o.insert("exceededTransferLimit".into(), json!(true));
    }
    Ok(Response::json(&out))
}

fn upload(asked: &Asked) -> Answer {
    if asked.request.method != "POST" {
        return Err(Error::new(405, "Uploads are made with POST"));
    }
    if !asked.readable().any(|l| asked.access(l.at) == Access::Edit) {
        return Err(shut(asked));
    }
    let file = asked.request.uploads.first().ok_or_else(|| Error::bad("an upload is the file of a multipart/form-data body"))?;
    let id = asked.server.keep_upload(file.clone()).map_err(Error::bad)?;
    Ok(Response::json(
        &json!({"success": true, "item": {"itemID": id, "itemName": file.file_name, "description": null, "date": crate::writer::now_ms(), "committed": true}}),
    ))
}
