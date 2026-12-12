//! Resolves address-only project origins against trusted saved definitions, never project IDs.
use crate::Session;
#[cfg(not(target_arch = "wasm32"))]
use crate::connections::{Connection, LoginReason, LoginRequest, database_key, layer_database};

pub(crate) fn clear_active() {
    #[cfg(not(target_arch = "wasm32"))]
    rustgis_data::source::duckdb::forget_connection_passwords();
}

pub(crate) fn restore_active(s: &mut Session) {
    #[cfg(not(target_arch = "wasm32"))]
    for (key, id) in s.database_logins.activations() {
        if let Some(pw) = s.database_logins.known_password(&id) {
            rustgis_data::source::duckdb::set_connection_password(&key, &id, Some(pw.expose()));
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = s;
}

#[cfg(not(target_arch = "wasm32"))]
fn groups(s: &Session) -> std::collections::BTreeMap<(&'static str, String), Vec<u32>> {
    let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
    for l in s.project.maps.iter().flat_map(|m| &m.layers) {
        // One opening off the frame is asked for once it has landed ([`notice_landed`]).
        let Some(src) = l.source.as_ref().filter(|src| !src.is_open() && !src.is_pending() && !src.reconnect_required()) else {
            continue;
        };
        let Some((_, db)) = layer_database(src) else { continue };
        let Some(key) = database_key(&crate::sources::redact(db)) else { continue };
        groups.entry(key).or_default().push(l.id);
    }
    groups
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn request_password(s: &mut Session, c: &Connection) {
    if let Some((kind, key)) = database_key(&c.address) {
        let layers = groups(s).remove(&(kind, key.clone())).unwrap_or_default();
        s.database_logins.request(LoginRequest {
            reason: LoginReason::Password,
            kind,
            key,
            connections: vec![c.id.clone()],
            layers,
            tiles: 0,
            opened: s.opened,
            prompted: false,
        });
    }
}

/// Resolves every unopened database of the project, and the web-service logins its layers read
/// with: a project was opened or imported.
pub(crate) fn resolve_project(s: &mut Session) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // A project a window opened opens its database layers off the frame, once the saved
        // logins they are read with are in.
        let deferred = s.deferred_databases.take();
        resolve(s, None, deferred.is_some());
        if let Some(still) = deferred {
            open_deferred(s, still);
        }
    }
    crate::service_logins::resolve(s, None);
}

/// A database whose layers a window is opening off the frame, said once they have all landed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct OpeningDatabase {
    key: (&'static str, String),
    /// The saved connection logged in with first, its password saved or for this session, said
    /// and asked again for as [`super::reopen`] does.
    login: Option<(Connection, bool, bool)>,
    /// Its layers opening, by map (its index) and layer id: ids are a map's own.
    layers: Vec<(usize, u32)>,
}

/// The layers of the project that `o` is opening: by map and id, and still reading its database.
#[cfg(not(target_arch = "wasm32"))]
fn opening_layers<'a>(maps: &'a mut [rustgis_map::Map], o: &'a OpeningDatabase) -> impl Iterator<Item = &'a mut rustgis_map::Layer> + 'a {
    maps.iter_mut().enumerate().flat_map(move |(m, map)| {
        map.layers.iter_mut().filter(move |l| {
            o.layers.contains(&(m, l.id))
                && l.source.as_ref().and_then(layer_database).and_then(|(_, db)| database_key(&crate::sources::redact(db))).as_ref()
                    == Some(&o.key)
        })
    })
}

/// Opens the project's saved database layers off the frame, one database's together
/// ([`rustgis_map::source::open_together`]), under the authority of the command that opened it.
#[cfg(not(target_arch = "wasm32"))]
fn open_deferred(s: &mut Session, still: rustgis_data::source::remote::Still) {
    type Group = (Vec<(usize, u32)>, Vec<rustgis_map::source::LocalOpen>);
    let mut groups = std::collections::BTreeMap::<(&'static str, String), Group>::new();
    rustgis_data::source::remote::with_captured_still(Some(still), || {
        for (m, l) in s.project.maps.iter_mut().enumerate().flat_map(|(m, map)| map.layers.iter_mut().map(move |l| (m, l))) {
            if !crate::cmd::project::database_needs_open(l) {
                continue;
            }
            let Some(src) = l.source.as_mut() else { continue };
            let Some(key) = layer_database(src).and_then(|(_, db)| database_key(&crate::sources::redact(db))) else { continue };
            if let Some(open) = src.defer_database_open() {
                let group = groups.entry(key).or_default();
                group.0.push((m, l.id));
                group.1.push(open);
            }
        }
    });
    for (key, (layers, opens)) in groups {
        rustgis_map::source::open_together(opens);
        match s.opening_databases.iter_mut().find(|o| o.key == key) {
            Some(o) => o.layers = layers,
            None => s.opening_databases.push(OpeningDatabase { key, login: None, layers }),
        }
    }
    // A login with no layer left to open is said as a reopen of none would be.
    let (idle, opening): (Vec<_>, Vec<_>) = std::mem::take(&mut s.opening_databases).into_iter().partition(|o| o.layers.is_empty());
    s.opening_databases = opening;
    for o in idle {
        if let Some((c, saved, session)) = o.login {
            super::reopened(s, &c, saved, session, &o.key, super::Reopened::default(), None);
        }
    }
}

/// Takes the database layers a window opened off the frame that have landed: once all of one
/// database's have, says how they opened and asks again for a login the server refused, as a
/// reopen in place would. Called each frame.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn notice_landed(s: &mut Session) {
    let mut i = 0;
    while let Some(o) = s.opening_databases.get(i) {
        let waiting = s.project.maps.iter().enumerate().any(|(m, map)| {
            map.layers
                .iter()
                .any(|l| o.layers.contains(&(m, l.id)) && l.source.as_ref().is_some_and(|src| src.opening_progress().is_some()))
        });
        if waiting {
            i += 1;
            continue;
        }
        let o = s.opening_databases.remove(i);
        let mut result = super::Reopened::default();
        let mut first_error = None;
        for l in opening_layers(&mut s.project.maps, &o) {
            // A layer not drawn yet takes what landed for it here.
            if l.source.as_ref().is_some_and(|src| !src.is_open() && src.is_pending()) {
                let _ = l.open_saved_source();
            }
            let Some(src) = l.source.as_ref() else { continue };
            if src.is_open() {
                result.opened += 1;
            } else {
                result.failed += 1;
                result.refused |= src.login;
                if let Some(e) = &src.error {
                    first_error.get_or_insert_with(|| e.clone());
                }
            }
        }
        match o.login {
            Some((c, saved, session)) => {
                let refused = result.refused;
                super::reopened(s, &c, saved, session, &o.key, result, first_error);
                if refused {
                    super::note_waiting_for(s, Some(&o.key));
                }
            }
            // Its login was asked for as the project opened (`resolve`); a login given since
            // opens them again (`connection.login`), never here on the frame.
            None if result.refused => super::note_waiting_for(s, Some(&o.key)),
            None => {}
        }
    }
}

/// Resolves only the databases `keys` names: a saved definition or a single layer change can only
/// affect those, so an unrelated database that is down is not connected to again on every edit.
pub(crate) fn resolve_keys(s: &mut Session, keys: &[(&'static str, String)]) {
    #[cfg(target_arch = "wasm32")]
    let _ = (s, keys);
    #[cfg(not(target_arch = "wasm32"))]
    resolve(s, Some(keys), false);
}

/// With `defer`, a login found is only made ready: the layers open off the frame after
/// ([`open_deferred`]).
#[cfg(not(target_arch = "wasm32"))]
fn resolve(s: &mut Session, only: Option<&[(&'static str, String)]>, defer: bool) {
    if !s.policy_allows_reserved() {
        return;
    }
    for ((kind, key), layers) in groups(s) {
        if let Some(only) = only
            && !only.iter().any(|(k, database)| *k == kind && *database == key)
        {
            continue;
        }
        use rustgis_data::source::duckdb;
        if duckdb::has_explicit_password(&key) {
            s.database_logins.clear_requests_for(kind, &key);
            continue;
        }
        let selected = s
            .database_logins
            .selection(kind, &key)
            .and_then(|id| s.connections.find(id))
            .filter(|c| database_key(&c.address).is_some_and(|k| k == (kind, key.clone())))
            .cloned();
        let matches: Vec<_> = s.connections.matching_key(kind, &key).into_iter().cloned().collect();
        let candidates: Vec<_> = matches.iter().filter(|c| c.remembered && !s.database_logins.is_rejected(&c.id)).cloned().collect();
        let chosen = if let Some(c) = selected {
            Some(c)
        } else if candidates.len() == 1 {
            candidates.first().cloned()
        } else {
            duckdb::set_connection_password(&key, "", None);
            s.database_logins.drop_activation(&key);
            if candidates.len() > 1 {
                let ids = candidates.iter().map(|c| c.id.clone()).collect();
                s.database_logins.request(LoginRequest {
                    reason: LoginReason::Choose,
                    kind,
                    key: key.clone(),
                    connections: ids,
                    layers: layers.clone(),
                    tiles: 0,
                    opened: s.opened,
                    prompted: false,
                });
            } else if let Some(c) = matches.iter().find(|c| s.database_logins.is_rejected(&c.id)) {
                request_password(s, c);
            }
            None
        };
        let Some(c) = chosen else { continue };
        match super::credential(s, &c) {
            Ok(Some((pw, saved))) => {
                super::activate(s, &c, pw.expose());
                if defer {
                    s.opening_databases.push(OpeningDatabase {
                        key: (kind, key.clone()),
                        login: Some((c.clone(), saved, !saved)),
                        layers: Vec::new(),
                    });
                } else {
                    super::reopen(s, &c, saved, !saved, super::ReopenMode::Automatic);
                }
            }
            Ok(None) => {
                duckdb::set_connection_password(&key, &c.id, None);
                s.database_logins.drop_activation(&key);
                request_password(s, &c);
            }
            Err(e) => {
                duckdb::set_connection_password(&key, &c.id, None);
                s.database_logins.drop_activation(&key);
                s.notify(e, true);
                request_password(s, &c);
            }
        }
    }
}
