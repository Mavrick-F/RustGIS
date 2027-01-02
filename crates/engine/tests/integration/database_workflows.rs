use crate::common::postgres_fixture::HeldPostgres;
use crate::common::{new_session, world};
use crate::process_fixture::isolate_process_test;
#[cfg(all(unix, not(target_arch = "wasm32")))]
use crate::process_fixture::isolate_process_test_with;
use rustgis_engine::{Project, Session};
use serde_json::{Value, json};

/// Edits saved to a live PostGIS database and read back, and every conflict refused:
/// `RUSTGIS_TEST_POSTGIS` names a database (`postgresql://…`) where the test may make and drop
/// two tables of its own.
#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "needs a live PostGIS database with table creation rights in RUSTGIS_TEST_POSTGIS"]
fn postgis_edits_live() {
    /// Drops the test's tables, however the test ends.
    struct Cleanup(String, String, String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Ok(mut c) = postgres::Client::connect(&self.0, postgres::NoTls) {
                let _ = c.batch_execute(&format!("DROP TABLE IF EXISTS public.{}; DROP TABLE IF EXISTS public.{}", self.1, self.2));
            }
        }
    }
    let Ok(url) = std::env::var("RUSTGIS_TEST_POSTGIS") else { return };
    let url = url.trim_start_matches("postgres:").to_string();
    let mut db = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let serial = format!("rustgis_edit_test_{}", std::process::id());
    let keyed = format!("{serial}_k");
    let _cleanup = Cleanup(url.clone(), serial.clone(), keyed.clone());
    db.batch_execute(&format!(
        "CREATE TABLE public.{serial} (id serial PRIMARY KEY, name text, pop numeric(12,3), geom geometry(Polygon, 3857));
         INSERT INTO public.{serial} (name, pop, geom) VALUES
           ('a', 12345.678, ST_Transform(ST_MakeEnvelope(10, 10, 10.1, 10.1, 4326), 3857)),
           ('b', 1.001, ST_Transform(ST_MakeEnvelope(11, 10, 11.1, 10.1, 4326), 3857)),
           ('c', 2.002, ST_Transform(ST_MakeEnvelope(12, 10, 12.1, 10.1, 4326), 3857));
         CREATE TABLE public.{keyed} (id int PRIMARY KEY, name text, geom geometry(Point, 4326));
         INSERT INTO public.{keyed} VALUES (1, 'one', ST_SetSRID(ST_MakePoint(1, 1), 4326)), (2, 'two', ST_SetSRID(ST_MakePoint(2, 2), 4326));"
    ))
    .unwrap();
    let name_of = |db: &mut postgres::Client, id: i32| -> Option<String> {
        db.query_opt(format!("SELECT name FROM public.{serial} WHERE id = $1").as_str(), &[&id]).unwrap().map(|r| r.get(0))
    };

    let mut s = new_session(Project::default());
    s.run("pg.connect", &json!({"connection": url})).unwrap();
    let r = s.run("pg.addLayer", &json!({"table": format!("public.{serial}"), "name": "T"})).unwrap();
    let id = r["layers"][0].as_u64().unwrap() as u32;
    s.map_mut().editing.settings.enabled = true;
    let row_of = |s: &Session, key: u64| s.map().layer(id).unwrap().dataset.features.iter().position(|f| f.id == key).unwrap();

    // Rename row 1, delete row 3, add a polygon: saved in one go.
    let r1 = row_of(&s, 1);
    s.run("edit.setValue", &json!({"layer": "T", "row": r1, "field": "name", "value": "renamed"})).unwrap();
    let r3 = row_of(&s, 3);
    s.map_mut().layer_mut(id).unwrap().selection = vec![r3];
    s.active_layer = Some(id);
    s.run("edit.delete", &json!({})).unwrap();
    s.run(
        "edit.addFeature",
        &json!({"layer": "T", "geometry": {"type": "Polygon", "coordinates": [[[13, 10], [13.1, 10], [13.1, 10.1], [13, 10.1], [13, 10]]]}, "attributes": {"name": "new", "pop": 4.5}}),
    )
    .unwrap();
    let r = s.run("pg.saveEdits", &json!({"layer": "T"})).unwrap();
    assert_eq!((r["inserted"].as_u64(), r["updated"].as_u64(), r["deleted"].as_u64()), (Some(1), Some(1), Some(1)), "{r}");
    let new_key = r["keys"][0].as_i64().unwrap() as i32;
    // Undone, the save isn't made again (its new row inserted twice); redone, it is the layer
    // as saved.
    assert!(s.run("edit.undo", &Value::Null).is_ok());
    let e = s.run("pg.saveEdits", &json!({"layer": "T"})).unwrap_err();
    assert!(e.contains("back before an edit saved"), "{e}");
    assert!(s.run("edit.redo", &Value::Null).is_ok());
    assert_eq!(s.run("pg.saveEdits", &json!({"layer": "T"})).unwrap()["saved"], false);
    assert_eq!(name_of(&mut db, 1).as_deref(), Some("renamed"));
    assert_eq!(name_of(&mut db, 3), None);
    let row = db
        .query_one(
            format!(
                "SELECT name, pop::text, ST_GeometryType(geom), ST_SRID(geom), round(ST_XMin(ST_Transform(geom, 4326))::numeric, 6)::text FROM public.{serial} WHERE id = $1"
            )
            .as_str(),
            &[&new_key],
        )
        .unwrap();
    assert_eq!(
        (row.get::<_, String>(0), row.get::<_, String>(1), row.get::<_, String>(2), row.get::<_, i32>(3), row.get::<_, String>(4)),
        ("new".into(), "4.500".into(), "ST_Polygon".into(), 3857, "13.000000".into())
    );
    // The numeric of a row whose name changed is as it was, to the last digit.
    let pop: String = db.query_one(format!("SELECT pop::text FROM public.{serial} WHERE id = 1").as_str(), &[]).unwrap().get(0);
    assert_eq!(pop, "12345.678");
    // The new feature took its key; nothing is left to save.
    assert!(s.map().layer(id).unwrap().dataset.features.iter().any(|f| f.id == new_key as u64));
    let r = s.run("pg.pendingEdits", &json!({"layer": "T"})).unwrap();
    assert_eq!((r["inserts"].as_u64(), r["updates"].as_u64(), r["deletes"].as_u64()), (Some(0), Some(0), Some(0)), "{r}");

    // Someone else renames row 1 while it is edited here: nothing is saved.
    db.execute(format!("UPDATE public.{serial} SET name = 'theirs' WHERE id = 1").as_str(), &[]).unwrap();
    let r1 = row_of(&s, 1);
    s.run("edit.setValue", &json!({"layer": "T", "row": r1, "field": "name", "value": "mine"})).unwrap();
    let e = s.run("pg.saveEdits", &json!({"layer": "T"})).unwrap_err();
    assert!(e.contains("row 1 was changed in the database"), "{e}");
    assert_eq!(name_of(&mut db, 1).as_deref(), Some("theirs"));
    // Discarded: the rows as they are now; and a row someone else changed that isn't edited here
    // is no conflict.
    s.run("pg.discardEdits", &json!({"layer": "T"})).unwrap();
    db.execute(format!("UPDATE public.{serial} SET name = 'theirs too' WHERE id = 2").as_str(), &[]).unwrap();
    let r1 = row_of(&s, 1);
    assert_eq!(s.map().layer(id).unwrap().dataset.value(r1, 1), &rustgis_data::Value::Text("theirs".into()));
    s.run("edit.setValue", &json!({"layer": "T", "row": r1, "field": "name", "value": "mine"})).unwrap();
    assert_eq!(s.run("pg.saveEdits", &json!({"layer": "T"})).unwrap()["updated"], 1);
    assert_eq!((name_of(&mut db, 1).as_deref(), name_of(&mut db, 2).as_deref()), (Some("mine"), Some("theirs too")));
    // A row someone else deleted can't be saved.
    db.execute(format!("DELETE FROM public.{serial} WHERE id = 1").as_str(), &[]).unwrap();
    let r1 = row_of(&s, 1);
    s.run("edit.setValue", &json!({"layer": "T", "row": r1, "field": "name", "value": "gone"})).unwrap();
    let e = s.run("pg.saveEdits", &json!({"layer": "T"})).unwrap_err();
    assert!(e.contains("row 1 was deleted from the database"), "{e}");

    // A table without a default key: a new row's key is its key field, which must be free.
    let r = s.run("pg.addLayer", &json!({"table": format!("public.{keyed}"), "name": "K"})).unwrap();
    let kid = r["layers"][0].as_u64().unwrap() as u32;
    let point = |id: i64, name: &str| json!({"layer": "K", "geometry": {"type": "Point", "coordinates": [3, 3]}, "attributes": {"id": id, "name": name}});
    s.run("edit.addFeature", &point(2, "taken")).unwrap();
    let e = s.run("pg.saveEdits", &json!({"layer": "K"})).unwrap_err();
    assert!(e.contains("a row with key 2 is already in the database"), "{e}");
    let rows = s.map().layer(kid).unwrap().dataset.features.len();
    s.map_mut().layer_mut(kid).unwrap().dataset.features.truncate_rows(rows - 1);
    s.run("edit.addFeature", &point(7, "seven")).unwrap();
    assert_eq!(s.run("pg.saveEdits", &json!({"layer": "K"})).unwrap()["keys"][0], 7);
    let n: i64 = db.query_one(format!("SELECT count(*) FROM public.{keyed} WHERE id = 7 AND name = 'seven'").as_str(), &[]).unwrap().get(0);
    assert_eq!(n, 1);
}

/// The same for a PostGIS layer, including keys at the signed 64-bit boundaries (`i64::MIN`,
/// `i64::MAX`), deleting only the top key, repeated adds, checkpoint restore, and `edit.paste`.
#[test]
fn a_script_gives_a_new_postgis_row_no_key_it_deleted() {
    use rustgis_map::source::{PostgisEdit, PostgisOrigin, RowVersion, row_hash};
    let setup = |keys: &[u64]| {
        let mut s = world();
        let layer = s.map_mut().layers.iter_mut().find(|l| l.name == "Cities").unwrap();
        layer.dataset.features.truncate_rows(keys.len());
        for (row, &key) in keys.iter().enumerate() {
            layer.dataset.features.set_id(row, key);
        }
        layer.postgis = Some(PostgisEdit {
            origin: PostgisOrigin {
                database: "postgres:host=127.0.0.1 port=1 dbname=gis".into(),
                table: "t".into(),
                family: None,
                crs: None,
            },
            key: "fid".into(),
            srid: 4326,
            writable: true,
            condition: None,
            limit: 0,
            versions: layer.dataset.features.rows().map(|f| (f.id(), RowVersion { version: 1, hash: row_hash(f) })).collect(),
        });
        s
    };
    let (min, max) = (i64::MIN.cast_unsigned(), i64::MAX.unsigned_abs());
    let add = "edit.addFeature {\"layer\": \"Cities\", \"geometry\": {\"type\": \"Point\", \"coordinates\": [9, 0]}}\n";

    // Deleting all rows and adding one never reuses a loaded key.
    for (keys, new) in [([1, 2], 3), ([1, max], 2), ([max - 1, max], 1), ([min, max], 1)] {
        let mut s = setup(&keys);
        let script = format!("select.rows {{\"layer\": \"Cities\", \"rows\": [0, 1]}}\nedit.delete {{\"layer\": \"Cities\"}}\n{add}");
        s.run("script.run", &json!({"script": script})).unwrap();
        let layer = s.map().layer_by_name("Cities").unwrap();
        assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), [new], "{keys:?}");
        let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
        assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (1, 0, 2), "{keys:?}");
    }

    // Deleting only the top key at `i64::MAX` (with or without a checkpoint restore) or adjacent
    // negative keys never reuses the deleted key.
    for (keys, want) in [([max - 1, max], [max - 1, 1]), ([min, min + 1], [min, 1])] {
        let delete_top = "select.rows {\"layer\": \"Cities\", \"rows\": [1]}\nedit.delete {\"layer\": \"Cities\"}\n";
        let with_restore =
            format!("project.checkpoint {{\"name\": \"a\"}}\n{delete_top}project.restore {{\"name\": \"a\"}}\n{delete_top}{add}");
        for script in [format!("{delete_top}{add}"), with_restore] {
            let mut s = setup(&keys);
            s.run("script.run", &json!({"script": script})).unwrap();
            let layer = s.map().layer_by_name("Cities").unwrap();
            assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), want, "{keys:?} / {script}");
            let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
            assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (1, 0, 1), "{keys:?} / {script}");
        }
    }

    // Repeated additions near `i64::MAX` and `i64::MIN` never march into another loaded key.
    for (rows_to_delete, expected_deletes, expected_ids) in [("[0, 1, 2]", 3, vec![1, 2, 3]), ("[1, 2]", 2, vec![max - 2, max - 1, 1, 2])] {
        let mut s = setup(&[max - 2, max, min]);
        let script = format!(
            "select.rows {{\"layer\": \"Cities\", \"rows\": {rows_to_delete}}}\nedit.delete {{\"layer\": \"Cities\"}}\n{add}{add}{add}"
        );
        s.run("script.run", &json!({"script": script})).unwrap();
        let layer = s.map().layer_by_name("Cities").unwrap();
        assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), expected_ids, "{rows_to_delete}");
        let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
        assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (3, 0, expected_deletes), "{rows_to_delete}");
    }

    // Deleting a single `i64::MAX - 1` row still lets `edit.paste` allocate a lower free key.
    let mut s = setup(&[max - 1]);
    let point =
        r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[9,0]}}]}"#;
    let paste = json!({"layer": "Cities", "text": point});
    let script =
        format!("select.rows {{\"layer\": \"Cities\", \"rows\": [0]}}\nedit.delete {{\"layer\": \"Cities\"}}\nedit.paste {paste}\n");
    s.run("script.run", &json!({"script": script})).unwrap();
    let layer = s.map().layer_by_name("Cities").unwrap();
    assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), [1]);
    let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
    assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (1, 0, 1));

    // A live `-1` (`u64::MAX`) key does not duplicate on add (both in a script and standalone).
    let neg_one = (-1_i64).cast_unsigned();
    for in_script in [true, false] {
        let mut s = setup(&[neg_one]);
        if in_script {
            s.run("script.run", &json!({"script": add})).unwrap();
        } else {
            s.run("edit.addFeature", &json!({"layer": "Cities", "geometry": {"type": "Point", "coordinates": [9, 0]}})).unwrap();
        }
        let layer = s.map().layer_by_name("Cities").unwrap();
        assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), [neg_one, 1], "in_script={in_script}");
        let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
        assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (1, 0, 0), "in_script={in_script}");
    }

    // Archive restore in a script preserves the original source ID of a high-key row.
    let mut s = setup(&[max - 2]);
    s.map_mut().layers.iter_mut().find(|l| l.name == "Cities").unwrap().design.archive = Some(Vec::new());
    let script = "select.rows {\"layer\": \"Cities\", \"rows\": [0]}\nedit.delete {\"layer\": \"Cities\"}\n\
                  data.archiveRestore {\"layer\": \"Cities\", \"time\": 0}\n";
    s.run("script.run", &json!({"script": script})).unwrap();
    let layer = s.map().layer_by_name("Cities").unwrap();
    assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), [max - 2]);
    let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
    assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (0, 0, 0));

    // Rekeying an archived insertion updates its archive record so `data.archiveRestore` removes it.
    let mut s = setup(&[max - 3, max - 2]);
    s.map_mut().layers.iter_mut().find(|l| l.name == "Cities").unwrap().design.archive = Some(Vec::new());
    let script = format!("select.rows {{\"layer\": \"Cities\", \"rows\": [1]}}\nedit.delete {{\"layer\": \"Cities\"}}\n{add}");
    s.run("script.run", &json!({"script": script})).unwrap();
    let layer = s.map().layer_by_name("Cities").unwrap();
    assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), [max - 3, max - 1]);
    let archive = layer.design.archive.as_ref().unwrap();
    assert_eq!(archive.last().unwrap().id, max - 1);
    assert_eq!(archive.last().unwrap().after.as_ref().unwrap().id, max - 1);
    s.run("data.archiveRestore", &json!({"layer": "Cities", "time": 0})).unwrap();
    let layer = s.map().layer_by_name("Cities").unwrap();
    assert_eq!(layer.dataset.features.rows().map(|f| f.id()).collect::<Vec<_>>(), [max - 3, max - 2]);
    let pending = layer.postgis.as_ref().unwrap().versions.changes(layer.dataset.features.rows());
    assert_eq!((pending.inserts.len(), pending.updates.len(), pending.deletes.len()), (0, 0, 0));
}

/// The desktop app connects to a database on a server and probes its tables on a thread of its own
/// before `layer.addDatabase` runs (#4605): what fails there is the command's failure, said as it
/// would be, without the password.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn add_database_reads_servers_ahead() {
    use rustgis_analysis::control::Control;
    let mut s = new_session(Project::default());
    for scheme in ["postgresql", "mysql", "mariadb", "mssql"] {
        let p = json!({"database": format!("{scheme}://u:s3cret@127.0.0.1:1/gis"), "password": "pw"});
        let read = rustgis_engine::cmd::reads::read_ahead(&mut s, "layer.addDatabase", &p).unwrap();
        assert!(read.reads(), "{scheme}");
        let read = read.run(&Control::new()).unwrap();
        // The password goes with the read, and isn't remembered before the command runs.
        use rustgis_data::source::duckdb::{Database, has_explicit_password};
        let (Database::Postgres(stored) | Database::Mysql(stored) | Database::Sqlserver(stored)) =
            Database::parse_secret(p["database"].as_str().unwrap()).0
        else {
            panic!("a database on a server")
        };
        assert!(!has_explicit_password(&stored), "{scheme}");
        let ahead = rustgis_engine::cmd::reads::read_land(&mut s, read).unwrap_err();
        let here = s.run("layer.addDatabase", &p).unwrap_err();
        assert_eq!(ahead, here);
        assert!(ahead.starts_with("gis: ") && !ahead.contains("s3cret") && !ahead.contains(":pw"), "{ahead}");
        assert!(s.map().layers.is_empty());
    }
}

/// A live PostGIS database added through the read the desktop app makes ahead: the same layers
/// as added where the command runs, and nothing added when it is cancelled.
#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "needs a live PostGIS database with geometry tables in RUSTGIS_TEST_POSTGIS"]
fn postgis_live_added_ahead() {
    use rustgis_analysis::control::Control;
    let Ok(dsn) = std::env::var("RUSTGIS_TEST_POSTGIS") else { return };
    let p = json!({"database": dsn});
    let layers = |s: &Session| s.map().layers.iter().map(|l| (l.name.clone(), l.feature_count())).collect::<Vec<_>>();
    let mut here = new_session(Project::default());
    let r = here.run("layer.addDatabase", &p).unwrap();
    let mut ahead = new_session(Project::default());
    let read = rustgis_engine::cmd::reads::read_ahead(&mut ahead, "layer.addDatabase", &p).unwrap();
    let read = read.run(&Control::new()).unwrap();
    let r2 = rustgis_engine::cmd::reads::read_land(&mut ahead, read).unwrap();
    assert_eq!(r["features"], r2["features"]);
    assert!(layers(&here).len() > 1, "{:?}", layers(&here));
    assert_eq!(layers(&here), layers(&ahead));
    // Cancelled once it has started (at its first check, after connecting): nothing added,
    // nothing to undo.
    let mut cancelled = new_session(Project::default());
    let read = rustgis_engine::cmd::reads::read_ahead(&mut cancelled, "layer.addDatabase", &p).unwrap();
    let e = read.run(&Control::cancelled_once_started()).err().unwrap_or_default();
    assert!(e.contains("cancelled") && !e.contains("before it started"), "{e}");
    assert!(cancelled.map().layers.is_empty() && !cancelled.can_undo());
}

/// Database login failures retain their typed code through saved-connection Test and Browse.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn database_login_codes_reach_saved_connection_commands() {
    if isolate_process_test("database_workflows::database_login_codes_reach_saved_connection_commands") {
        return;
    }
    use rustgis_data::{DataError, error::ErrorCode, source::postgis};
    let server = HeldPostgres::starting(0, true);
    let address = server.dsn();
    // `connect` takes the address without its `postgres:`. With it, the host isn't read and `localhost`
    // serves instead: where that is also `::1`, its refused connection hides the server's answer.
    let rustgis_data::source::duckdb::Database::Postgres(key) = rustgis_data::source::duckdb::Database::parse(&address) else {
        panic!("the fixture must name PostgreSQL");
    };
    // The mock's first connection drops without replying: transport isn't a login refusal.
    let transport = postgis::connect(&key, false).err().unwrap();
    assert_eq!(transport.code(), None);
    let missing = postgis::connect(&key, false).err().unwrap();
    assert!(missing.to_string().contains("password missing"), "{missing}");
    assert_eq!(missing.code(), Some(ErrorCode::SourceAccessDenied));
    assert!(!missing.to_string().starts_with("[error."));
    let plain = DataError::Format("login refused: HTTP 403".into());
    assert_eq!(plain.code(), None);
    assert_eq!(ErrorCode::from_message(&plain.with_context("source")), None);

    // Command paths use only the fixture credential, including Browse's fallback.
    rustgis_data::source::duckdb::remember_password(&key, "mock-password");
    let mut session = new_session(Project::default());
    session.run("connection.new", &json!({"kind":"postgres", "name":"Access test", "address":address})).unwrap();
    let error = session.run("connection.test", &json!({"id":"Access test", "password":"mock-password"})).unwrap_err();
    assert_eq!(ErrorCode::from_message(&error), Some(ErrorCode::SourceAccessDenied), "{error}");
    assert!(error.contains("password authentication failed"), "{error}");
    assert!(!error.contains("mock-password"), "{error}");
    let browse = session.run("connection.browse", &json!({"id":"Access test"})).unwrap_err();
    assert_eq!(ErrorCode::from_message(&browse), Some(ErrorCode::SourceAccessDenied), "{browse}");
}

/// Public editing commands keep a proven refused login, without changing the failed run's state.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn database_login_codes_reach_postgis_commands() {
    if isolate_process_test("database_workflows::database_login_codes_reach_postgis_commands") {
        return;
    }
    use rustgis_data::{error::ErrorCode, source::duckdb::Database};
    use rustgis_map::source::{PostgisEdit, PostgisOrigin};
    // `HeldPostgres::starting(0, true)` closes the first connection without an answer so the
    // initial `pg.connect` exercises an uncoded transport failure before login refusals below.
    let server = HeldPostgres::starting(0, true);
    let address = server.dsn();
    let Database::Postgres(dsn) = Database::parse(&address) else { panic!("PostgreSQL fixture") };
    let mut s = world();
    let before = serde_json::to_value(&s.project).unwrap();
    let ordinary = s.run("pg.connect", &json!({"connection":address,"password":"fixture-first"})).unwrap_err();
    assert_eq!(ErrorCode::from_message(&ordinary), None, "{ordinary}");
    assert!(ordinary.starts_with("held: "), "{ordinary}");
    assert!(s.postgis.is_none());
    assert_eq!(serde_json::to_value(&s.project).unwrap(), before);
    s.postgis = Some(dsn.clone());
    let layer = &mut s.map_mut().layers[0];
    let name = layer.name.clone();
    layer.postgis = Some(PostgisEdit {
        origin: PostgisOrigin { database: address.clone(), table: "roads".into(), family: None, crs: None },
        key: "id".into(),
        srid: 4326,
        writable: true,
        condition: None,
        limit: 0,
        versions: Default::default(),
    });
    let before = serde_json::to_value(&s.project).unwrap();
    let history = (s.undo_depth(), s.redo_labels().count(), s.dirty());
    let mut codes = Vec::new();
    for (command, params) in [
        ("pg.connect", json!({"connection":address,"password":"fixture-retry"})),
        ("pg.tables", json!({})),
        ("pg.addLayer", json!({"table":"roads"})),
        ("pg.saveEdits", json!({"layer":name})),
        ("pg.discardEdits", json!({"layer":name})),
    ] {
        let notices = s.notices.len();
        let error = s.run(command, &params).unwrap_err();
        codes.push((command, ErrorCode::from_message(&error)));
        assert!(error.contains("held: password authentication failed"), "{command}: {error}");
        assert!(!error.contains("fixture-"), "{command}: {error}");
        if matches!(command, "pg.saveEdits" | "pg.discardEdits") {
            assert!(error.ends_with("(connect again: Home › Add Data › Database…, Load for editing)"), "{error}");
        }
        assert_eq!(serde_json::to_value(&s.project).unwrap(), before, "{command}");
        assert_eq!((s.undo_depth(), s.redo_labels().count(), s.dirty()), history, "{command}");
        assert_eq!(s.notices.len(), notices + 1, "{command}");
        assert!(s.notices.last().is_some_and(|n| n.error && n.text == error), "{command}");
        assert_eq!(s.postgis.as_deref(), Some(dsn.as_str()));
    }
    assert_eq!(*server.passwords.lock().unwrap(), vec!["fixture-retry"; 5]);
    assert!(codes.iter().all(|(_, code)| *code == Some(ErrorCode::SourceAccessDenied)), "{codes:?}");
}

/// A refused login is reported even when another address of the host cannot be reached, in
/// either order: libpq stops trying a host's addresses once one reaches authentication (#5371).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn database_login_answer_survives_an_unreachable_address() {
    let server = HeldPostgres::start(0);
    for hosts in ["127.0.0.1,::1", "::1,127.0.0.1"] {
        let address = format!("postgres:host={hosts} port={} dbname=held user=me sslmode=disable", server.port);
        let mut s = world();
        let mut params = serde_json::Map::new();
        params.insert("connection".into(), serde_json::Value::String(address));
        params.insert("password".into(), serde_json::Value::String("fixture-wrong".into()));
        let error = s.run("pg.connect", &serde_json::Value::Object(params)).unwrap_err();
        assert_eq!(
            rustgis_data::error::ErrorCode::from_message(&error),
            Some(rustgis_data::error::ErrorCode::SourceAccessDenied),
            "{hosts}: {error}"
        );
        assert!(error.contains("password authentication failed"), "{hosts}: {error}");
    }
}

/// A typed cache failure survives the SQL adapters; ordinary validation and Cancel stay plain.
#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn sql_commands_keep_typed_io_errors() {
    use rustgis_data::{error::ErrorCode, source::duckdb};
    use std::os::unix::fs::PermissionsExt;
    let serial = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let cache = std::env::temp_dir().join(format!("rustgis-sql-errors-{}-{serial}", std::process::id()));
    if isolate_process_test_with("database_workflows::sql_commands_keep_typed_io_errors", &[("RUSTGIS_DUCKDB_CACHE", &cache)]) {
        return;
    }
    if !duckdb::test_runs().unwrap() {
        return;
    }
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let cache = duckdb::cache_dir().unwrap();
    std::fs::create_dir(&cache).unwrap();
    let _cleanup = Cleanup(cache.clone());
    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(cache.join("permission-probe"), b"").is_ok() {
        assert!(
            std::env::var_os("RUSTGIS_REQUIRE_DUCKDB").is_none_or(|v| v.is_empty()),
            "RUSTGIS_REQUIRE_DUCKDB is set, but this runner can write to a mode-0500 directory"
        );
        eprintln!("skipping read-only cache case: this runner can write to a mode-0500 directory");
        return;
    }
    let mut s = world();
    let before = serde_json::to_value(&s.project).unwrap();
    let history = (s.undo_depth(), s.redo_labels().count(), s.dirty());
    let notices = s.notices.len();
    let query = s.run("sql.query", &json!({"sql":"SELECT 1"})).unwrap_err();
    let add_sql = s.run("layer.addSql", &json!({"sql":"SELECT 1"})).unwrap_err();
    let schema = s.run("sql.schema", &json!({"database":"postgres:host=localhost dbname=held"})).unwrap_err();
    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o700)).unwrap();
    let invalid = s.run("sql.query", &json!({"sql":" "})).unwrap_err();
    let add_invalid = s.run("layer.addSql", &json!({"sql":" "})).unwrap_err();
    let missing = s.run("sql.schema", &json!({"database":cache.join("missing.duckdb")})).unwrap_err();
    let cancelled = {
        let control = rustgis_analysis::control::Control::new();
        control.cancel();
        let _control = rustgis_data::progress::install(Some(control));
        s.run("sql.query", &json!({"sql":"SELECT 1"})).unwrap_err()
    };
    let add_cancelled = {
        let control = rustgis_analysis::control::Control::new();
        control.cancel();
        let _control = rustgis_data::progress::install(Some(control));
        s.run("layer.addSql", &json!({"sql":"SELECT 1"})).unwrap_err()
    };
    assert_eq!(
        (ErrorCode::from_message(&query), ErrorCode::from_message(&add_sql), ErrorCode::from_message(&schema)),
        (Some(ErrorCode::PermissionDenied), Some(ErrorCode::PermissionDenied), Some(ErrorCode::PermissionDenied)),
        "query: {query}; add_sql: {add_sql}; schema: {schema}"
    );
    assert!(schema.contains("held: "), "{schema}");
    assert_eq!(invalid, "the query is empty");
    assert_eq!(add_invalid, "the query is empty");
    assert_eq!(ErrorCode::from_message(&missing), None, "{missing}");
    assert_eq!(missing, format!("missing: {}: no such database", cache.join("missing.duckdb").display()));
    assert_eq!(cancelled, "cancelled");
    assert_eq!(add_cancelled, "cancelled");
    assert_eq!(serde_json::to_value(&s.project).unwrap(), before);
    assert_eq!((s.undo_depth(), s.redo_labels().count(), s.dirty()), history);
    assert_eq!(s.notices.len(), notices + 8);
    for (notice, error) in
        s.notices[notices..].iter().zip([query, add_sql, schema, invalid, add_invalid, missing, cancelled, add_cancelled])
    {
        assert!(notice.error && notice.text == error, "{notice:?}");
    }
}
