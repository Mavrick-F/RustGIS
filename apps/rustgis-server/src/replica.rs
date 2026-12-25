//! Replicas: a client takes a copy of layers, edits it away from the server, and later sends its
//! edits and is sent what others changed since. As JSON; the SQLite databases Field Maps takes
//! offline are in a format of Esri's that isn't published, so they are refused by name.
//!
//! Where both changed a feature, the client's edit is made last and wins, field by field, as on
//! Esri's servers; how many it was made over is said.

use rustgis_data::loss::LossCode;
use serde_json::{Map as Object, Value as Json, json};

use crate::esri::{self, Answer, Error, internal};
use crate::http::Response;
use crate::search;
use crate::server::Asked;
use crate::store::{Change, Replica};
use crate::world::{Said, Served, read_global_id};
use crate::writer::{Batch, Key, LayerEdits, now_ms, random};

/// Most features one replica holds.
const MAX_FEATURES: usize = 100_000;

pub fn route(asked: &Asked, path: &[&str]) -> Answer {
    match path {
        ["extractChanges"] => extract(asked),
        ["replicas"] => {
            let mine = mine(asked)?;
            Ok(Response::json(&mine.iter().map(|r| json!({"replicaName": r.name, "replicaID": r.id})).collect::<Json>()))
        }
        ["replicas", id] => one(asked, id).map(|r| Response::json(&info(&r))),
        [call] if asked.request.method != "POST" => Err(Error::new(405, &format!("{call} is made with POST"))),
        ["createReplica"] => create(asked),
        ["synchronizeReplica"] => synchronize(asked),
        ["unRegisterReplica"] => {
            let r = one(asked, asked.request.param("replicaID").unwrap_or_default())?;
            let gone = asked.server.writer.run(move |w| w.store().remove_replica(&r.id)).and_then(|r| r).map_err(internal)?;
            Ok(Response::json(&json!({"success": gone})))
        }
        _ => Err(Error::new(404, "Not found")),
    }
}

/// The caller's replicas: another's aren't listed, nor said to be there.
fn mine(asked: &Asked) -> Result<Vec<Replica>, Error> {
    let who = asked.caller.shown();
    let all = asked.server.auth.store().replicas().map_err(internal)?;
    Ok(all.into_iter().filter(|r| r.owner.eq_ignore_ascii_case(&who)).collect())
}

fn one(asked: &Asked, id: &str) -> Result<Replica, Error> {
    let not = || Error::bad(format!("there is no replica '{id}'"));
    let id = read_global_id(id).ok_or_else(not)?;
    mine(asked)?.into_iter().find(|r| r.id == id).ok_or_else(not)
}

fn bare(id: &str) -> &str {
    id.trim_matches(['{', '}'])
}

fn info(r: &Replica) -> Json {
    json!({
        "replicaName": r.name, "replicaID": bare(&r.id), "replicaOwner": r.owner, "targetType": "client", "syncDirection": "bidirectional",
        "creationDate": r.created, "lastSyncDate": r.synced, "syncModel": r.detail.get("model"), "layers": r.detail.get("layers"),
        "layerServerGens": gens(r),
    })
}

/// Each layer's generation, as kept: up to where its client has been sent changes.
fn gens(r: &Replica) -> Json {
    let layers = r.detail.get("layers").and_then(Json::as_array).cloned().unwrap_or_default();
    layers.iter().map(|l| json!({"id": l.get("id"), "minServerGen": 0, "serverGen": l.get("serverGen")})).collect()
}

fn json_only(asked: &Asked) -> Result<(), Error> {
    match asked.request.param("dataFormat").map(str::to_ascii_lowercase).as_deref() {
        None | Some("json") => Ok(()),
        Some(other) => Err(Error::bad(format!(
            "dataFormat {other} isn't supported, only json: offline maps in Field Maps and ArcGIS Pro use Esri's own database format, which this server doesn't write"
        ))),
    }
}

/// The filter a replica's layer has, kept with it for each later synchronization.
fn filter_of(asked: &Asked, l: &Served, kept: &Json) -> Result<search::Filter, Error> {
    let mut r = asked.request.clone();
    r.params.clear();
    for (name, key) in [("where", "where"), ("geometry", "geometry"), ("inSR", "inSR"), ("spatialRel", "spatialRel")] {
        if let Some(v) = kept.get(key).and_then(Json::as_str) {
            r.params.insert(name.to_ascii_lowercase(), v.to_string());
        }
    }
    esri::filter_of(&r, l)
}

fn create(asked: &Asked) -> Answer {
    let r = asked.request;
    json_only(asked)?;
    if r.flag("async") {
        return Err(Error::bad("async isn't supported: replicas are answered at once"));
    }
    let model = r.param("syncModel").unwrap_or("perLayer");
    if !["perLayer", "perReplica", "none"].contains(&model) {
        return Err(Error::bad(format!("syncModel '{model}': it is perLayer, perReplica or none")));
    }
    let ids = r.param("layers").ok_or_else(|| Error::bad("layers is required"))?;
    let queries: Json = r
        .param("layerQueries")
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| Error::bad(format!("layerQueries: {e}")))?
        .unwrap_or(Json::Null);
    let with_files = r.flag("returnAttachments");
    let generation = asked.world.generation;
    let (mut kept, mut layers, mut lost, mut total) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for id in ids.trim_matches(['[', ']']).split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let l = asked.layer(id)?;
        let mut mine = Object::new();
        mine.insert("id".into(), json!(l.at));
        mine.insert("serverGen".into(), json!(generation));
        let q = queries.get(id);
        if let Some(w) = q.and_then(|q| q.get("where")).and_then(Json::as_str) {
            mine.insert("where".into(), json!(w));
        }
        if q.and_then(|q| q.get("useGeometry")).and_then(Json::as_bool) != Some(false) {
            for (param, key) in [("geometry", "geometry"), ("inSR", "inSR"), ("spatialRel", "spatialRel")] {
                if let Some(v) = r.param(param) {
                    mine.insert(key.into(), json!(v));
                }
            }
        }
        let mine = Json::Object(mine);
        let filter = filter_of(asked, &l, &mine)?;
        let rows = if q.and_then(|q| q.get("queryOption")).and_then(Json::as_str) == Some("none") {
            Vec::new()
        } else {
            search::rows(&l, &filter)
        };
        total += rows.len();
        if total > MAX_FEATURES {
            return Err(Error::bad(format!(
                "the replica would hold more than {MAX_FEATURES} features: ask for a smaller area (geometry) or fewer (layerQueries)"
            )));
        }
        let features: Vec<Json> = rows.iter().map(|&row| esri::feature_json(&l, row, &mut lost)).collect();
        let mut layer = json!({"id": l.at, "features": features});
        if with_files && let Some(o) = layer.as_object_mut() {
            o.insert("attachments".into(), files(asked, &l, -1, generation, Some(&rows))?);
        }
        layers.push(layer);
        kept.push(mine);
    }
    if kept.is_empty() {
        return Err(Error::bad("layers is a list of layer ids"));
    }
    let id = crate::world::global_id(random()?, 4);
    let now = now_ms();
    let name = r.param("replicaName").map_or_else(|| format!("replica-{now}"), |n| n.chars().take(200).collect());
    let made =
        Replica { id, name, owner: asked.caller.shown(), created: now, synced: now, detail: json!({"model": model, "layers": kept}) };
    let mut out = json!({
        "replicaName": made.name, "replicaID": bare(&made.id), "targetType": "client", "transportType": "esriTransportTypeEmbedded",
        "responseType": "esriReplicaResponseTypeData", "syncModel": model, "syncDirection": "bidirectional",
        "layerServerGens": gens(&made), "replicaServerGen": generation, "layers": layers,
    });
    say(&mut out, &lost);
    if model != "none" {
        asked.server.writer.run(move |w| w.store().put_replica(&made)).and_then(|r| r).map_err(internal)?;
    }
    Ok(esri::with_losses(Response::json(&out), &lost))
}

fn say(out: &mut Json, lost: &[Said]) {
    if !lost.is_empty()
        && let Some(o) = out.as_object_mut()
    {
        o.insert("rustgisLosses".into(), esri::losses_json(lost));
    }
}

/// Attachments added to a layer after one generation up to another, of all its features or some.
fn files(asked: &Asked, l: &Served, after: i64, until: i64, rows: Option<&[usize]>) -> Result<Json, Error> {
    let found = asked.server.auth.store().attachments_since(l.layer, after, until).map_err(internal)?;
    let base = asked.request.base(asked.server.trust_proxy);
    let of_these = |oid| rows.is_none_or(|rows| l.row_of(oid).is_some_and(|row| rows.binary_search(&row).is_ok()));
    Ok(found
        .iter()
        .filter(|a| of_these(a.oid))
        .map(|a| {
            json!({"attachmentId": a.id, "globalId": a.gid, "parentGlobalId": a.parent, "name": a.name, "contentType": a.content_type, "size": a.size,
                   "url": format!("{base}/arcgis/rest/services/{}/FeatureServer/{}/{}/attachments/{}", crate::http::encode(&asked.server.name), l.at, a.oid, a.id)})
        })
        .collect())
}

/// What changed of a layer between two generations, each feature once, as it is now: added,
/// updated or deleted. A feature added and deleted between them isn't there at all.
fn net(changes: &[Change]) -> (Vec<i64>, Vec<i64>, Vec<String>) {
    let mut by_row: std::collections::BTreeMap<i64, (char, char, &str)> = std::collections::BTreeMap::new();
    for c in changes {
        by_row.entry(c.oid).and_modify(|e| e.1 = c.kind).or_insert((c.kind, c.kind, &c.gid));
    }
    let (mut adds, mut updates, mut deletes) = (Vec::new(), Vec::new(), Vec::new());
    for (oid, (first, last, gid)) in by_row {
        match (first, last) {
            ('a', 'd') => {}
            (_, 'd') => deletes.push(gid.to_string()),
            ('a', _) => adds.push(oid),
            _ => updates.push(oid),
        }
    }
    (adds, updates, deletes)
}

/// A layer's changes for a client: features as they are now, and the global ids of those gone.
/// `within` is the replica's own filter: a feature that was moved or changed out of it is sent as
/// deleted.
fn changes_json(l: &Served, changes: &[Change], within: Option<&search::Filter>, lost: &mut Vec<Said>) -> Json {
    let (adds, updates, mut gone) = net(changes);
    let inside: Option<std::collections::HashSet<usize>> = within.map(|f| search::rows(l, f).into_iter().collect());
    let mut features = |ids: Vec<i64>, gone: &mut Vec<String>, known: bool| -> Vec<Json> {
        let mut out = Vec::new();
        for row in ids.into_iter().filter_map(|id| l.row_of(id)) {
            if inside.as_ref().is_none_or(|i| i.contains(&row)) {
                out.push(esri::feature_json(l, row, lost));
            } else if known {
                gone.push(l.gid(row).to_string());
            }
        }
        out
    };
    let adds = features(adds, &mut gone, false);
    let updates = features(updates, &mut gone, true);
    json!({"adds": adds, "updates": updates, "deleteIds": gone})
}

fn extract(asked: &Asked) -> Answer {
    let r = asked.request;
    json_only(asked)?;
    let gens: Json = r
        .param("layerServerGens")
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| Error::bad(format!("layerServerGens: {e}")))?
        .unwrap_or(Json::Null);
    let from = |at: usize| -> Option<i64> {
        gens.as_array()?.iter().find(|g| g.get("id").and_then(Json::as_u64) == Some(at as u64))?.get("serverGen")?.as_i64()
    };
    let ids = r.param("layers").ok_or_else(|| Error::bad("layers is required"))?;
    let ids_only = r.flag("returnIdsOnly");
    let until = asked.world.generation;
    let (mut edits, mut now, mut lost) = (Vec::new(), Vec::new(), Vec::new());
    for id in ids.trim_matches(['[', ']']).split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let l = asked.layer(id)?;
        let after = from(l.at).ok_or_else(|| Error::bad(format!("layerServerGens has no serverGen for layer {id}")))?;
        let changes = asked.server.auth.store().changes(l.layer, after, until, None).map_err(internal)?;
        edits.push(if ids_only {
            let (adds, updates, deletes) = net(&changes);
            json!({"id": l.at, "objectIds": {"adds": adds, "updates": updates, "deletes": deletes}})
        } else {
            json!({"id": l.at, "features": changes_json(&l, &changes, None, &mut lost)})
        });
        now.push(json!({"id": l.at, "minServerGen": 0, "serverGen": until}));
    }
    let mut out = json!({"layerServerGens": now, "transportType": "esriTransportTypeEmbedded", "responseType": "esriDataChangesResponseTypeEdits", "edits": edits});
    say(&mut out, &lost);
    Ok(esri::with_losses(Response::json(&out), &lost))
}

fn synchronize(asked: &Asked) -> Answer {
    let r = asked.request;
    json_only(asked)?;
    let replica = one(asked, r.param("replicaID").unwrap_or_default())?;
    if replica.detail.get("model").and_then(Json::as_str) == Some("none") {
        return Err(Error::bad("the replica was made with syncModel none, which doesn't synchronize"));
    }
    let direction = r.param("syncDirection").unwrap_or("bidirectional").to_ascii_lowercase();
    let (up, down) = match direction.as_str() {
        "bidirectional" => (true, true),
        "upload" => (true, false),
        "download" | "snapshot" => (false, true),
        other => return Err(Error::bad(format!("syncDirection '{other}': it is bidirectional, upload or download"))),
    };
    let sync: Json = r
        .param("syncLayers")
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| Error::bad(format!("syncLayers: {e}")))?
        .unwrap_or(Json::Null);
    let whole = r.param("replicaServerGen").and_then(|g| g.trim().parse::<i64>().ok());
    let mut layers = replica.detail.get("layers").and_then(Json::as_array).cloned().unwrap_or_default();
    // Where the client says it is, else where it was last brought to.
    let after: Vec<(usize, i64)> = layers
        .iter()
        .filter_map(|l| {
            let at = l.get("id").and_then(Json::as_u64)?;
            let said = sync
                .as_array()
                .and_then(|s| s.iter().find(|s| s.get("id").and_then(Json::as_u64) == Some(at)))
                .and_then(|s| s.get("serverGen"))
                .and_then(Json::as_i64);
            Some((usize::try_from(at).ok()?, said.or(whole).or_else(|| l.get("serverGen").and_then(Json::as_i64)).unwrap_or(0)))
        })
        .collect();
    let given: Vec<Json> = match r.param("edits").filter(|_| up) {
        Some(t) => serde_json::from_str(t).map_err(|e| Error::bad(format!("edits: {e}")))?,
        None => Vec::new(),
    };
    let mut batch = Batch {
        who: asked.caller.shown(),
        rollback: esri::wants_rollback(r) && r.param("rollbackOnFailure").is_some(),
        by_gid: true,
        replica: Some(replica.id.clone()),
        layers: Vec::new(),
    };
    let mut over = 0usize;
    for part in &given {
        let at = part
            .get("id")
            .and_then(Json::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .ok_or_else(|| Error::bad("each of the edits needs its layer's id"))?;
        let Some(&(_, since)) = after.iter().find(|(i, _)| *i == at) else {
            return Err(Error::bad(format!("layer {at} isn't in the replica")));
        };
        let l = asked.layer(&at.to_string())?;
        esri::may_edit(asked, at)?;
        let features = part.get("features").cloned().unwrap_or(Json::Null);
        let of = |k: &str| features.get(k).and_then(Json::as_array).cloned().unwrap_or_default();
        let deletes = esri::keys(features.get("deleteIds").or_else(|| features.get("deletes")).unwrap_or(&Json::Null), "deleteIds")?;
        if deletes.iter().any(|k| matches!(k, Key::Oid(_))) {
            return Err(Error::bad("deleteIds are global ids"));
        }
        let edits = LayerEdits { at, adds: of("adds"), updates: of("updates"), deletes, ..LayerEdits::default() };
        let theirs = asked.server.auth.store().changes(l.layer, since, asked.world.generation, Some(&replica.id)).map_err(internal)?;
        let named = |f: &Json| {
            f.get("attributes")
                .and_then(Json::as_object)
                .and_then(|a| a.iter().find(|(k, _)| k.eq_ignore_ascii_case("globalid")))
                .and_then(|(_, v)| v.as_str())
                .and_then(read_global_id)
        };
        over += edits.updates.iter().filter_map(named).filter(|gid| theirs.iter().any(|c| c.gid == *gid && c.kind == 'u')).count();
        batch.layers.push(edits);
    }
    let outcome = if batch.layers.is_empty() { None } else { Some(esri::run(asked, batch)?) };
    let mut lost = outcome.as_ref().map(|o| o.losses.clone()).unwrap_or_default();
    if over > 0 {
        esri::lose(
            &mut lost,
            LossCode::DroppedValue,
            &format!("{over} features were changed by others since: the values this replica sent were written over theirs"),
        );
    }
    // The layers as they are with those edits in them.
    let asked = Asked::new(asked.server, r, asked.caller.clone());
    let until = asked.world.generation;
    let mut edits = Vec::new();
    for (l, &(at, since)) in layers.iter_mut().zip(&after) {
        let served = asked.layer(&at.to_string())?;
        let mut one = Object::new();
        one.insert("id".into(), json!(at));
        if let Some(d) = outcome.as_ref().and_then(|o| o.layers.iter().find(|d| d.at == at)) {
            one.insert("addResults".into(), esri::results(&d.adds, None));
            one.insert("updateResults".into(), esri::results(&d.updates, None));
            one.insert("deleteResults".into(), esri::results(&d.deletes, None));
        }
        if down {
            let filter = filter_of(&asked, &served, l)?;
            let theirs = asked.server.auth.store().changes(served.layer, since, until, Some(&replica.id)).map_err(internal)?;
            one.insert("features".into(), changes_json(&served, &theirs, Some(&filter), &mut lost));
            one.insert("attachments".into(), json!({"adds": files(&asked, &served, since, until, None)?}));
            if let Some(o) = l.as_object_mut() {
                o.insert("serverGen".into(), json!(until));
            }
        }
        edits.push(Json::Object(one));
    }
    let model = replica.detail.get("model").cloned().unwrap_or(Json::Null);
    let kept = Replica { synced: now_ms(), detail: json!({"model": model, "layers": layers}), ..replica };
    let mut out = json!({
        "replicaID": bare(&kept.id), "replicaName": kept.name, "layerServerGens": gens(&kept), "replicaServerGen": until,
        "transportType": "esriTransportTypeEmbedded", "responseType": "esriReplicaResponseTypeEdits", "edits": edits,
    });
    say(&mut out, &lost);
    asked.server.writer.run(move |w| w.store().put_replica(&kept)).and_then(|r| r).map_err(internal)?;
    Ok(esri::with_losses(Response::json(&out), &lost))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_come_down_to_what_became_of_each_feature() {
        let c = |generation, oid, kind| Change { generation, oid, gid: format!("g{oid}"), kind, geometry: false };
        let all = [c(1, 1, 'a'), c(2, 1, 'u'), c(2, 2, 'u'), c(3, 3, 'a'), c(4, 3, 'd'), c(5, 4, 'u'), c(6, 4, 'd')];
        assert_eq!(net(&all), (vec![1], vec![2], vec!["g4".to_string()]));
    }
}
