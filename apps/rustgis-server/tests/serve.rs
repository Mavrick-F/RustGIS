//! The server as its clients see it: started on a free port, asked over HTTP.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};

use rustgis_data::{Coord, Dataset, DateTime, Field, FieldType, Geometry, GeometryType, Value, esripbf};
use rustgis_server::{Access, Options, Running, Server};
use serde_json::{Value as Json, json};

/// A folder of a test's own, removed after it.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("rustgis-server-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Dir(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn options(dir: &Path, project: Option<PathBuf>) -> Options {
    Options {
        project,
        db: dir.join("server.sqlite"),
        address: SocketAddr::from(([127, 0, 0, 1], 0)),
        name: "Test".into(),
        anonymous: None,
        origins: Vec::new(),
        trust_proxy: false,
        log: false,
    }
}

struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Json {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
}

/// Sends bytes as they are, and reads the answer.
fn raw(at: SocketAddr, request: &[u8]) -> Option<Answer> {
    let mut s = TcpStream::connect(at).unwrap();
    s.set_read_timeout(Some(std::time::Duration::from_secs(30))).unwrap();
    // A server that has refused the request already may have closed its side.
    let _ = s.write_all(request);
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut all = Vec::new();
    let _ = s.read_to_end(&mut all);
    let end = all.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&all[..end]).into_owned();
    Some(Answer { status: head.split(' ').nth(1)?.parse().ok()?, head, body: all[end + 4..].to_vec() })
}

struct Client {
    at: SocketAddr,
    header: String,
}

impl Client {
    fn of(r: &Running) -> Client {
        Client { at: r.address, header: String::new() }
    }

    fn get(&self, path: &str) -> Answer {
        let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{}Connection: close\r\n\r\n", self.header);
        raw(self.at, request.as_bytes()).unwrap()
    }

    fn post(&self, path: &str, form: &[(&str, &str)]) -> Answer {
        let body: Vec<String> = form.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
        let body = body.join("&");
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\n{}Connection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
            self.header,
            body.len()
        );
        raw(self.at, request.as_bytes()).unwrap()
    }

    fn query(&self, layer: usize, rest: &str) -> Json {
        self.get(&format!("{SERVICE}/{layer}/query?f=json&{rest}")).json()
    }
}

fn encode(v: &str) -> String {
    v.bytes().map(|b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

const SERVICE: &str = "/arcgis/rest/services/Test/FeatureServer";

/// A project of one layer: points with every kind of value.
fn data(dir: &Path) -> PathBuf {
    let field = |name: &str, ty| Field::new(name, ty);
    let fields = vec![
        field("name", FieldType::Text),
        field("n", FieldType::Integer),
        field("size", FieldType::Double),
        field("seen", FieldType::DateTime),
        field("ok", FieldType::Boolean),
    ];
    let mut ds = Dataset::new("points", GeometryType::Point, fields);
    for i in 0..20i64 {
        let seen = DateTime::parse(&format!("2024-01-{:02}T10:00:00Z", i + 1)).unwrap();
        let values =
            vec![Value::Text(format!("p{i}")), Value::Int(i), Value::Float(i as f64 + 0.5), Value::DateTime(seen), Value::Bool(i % 2 == 0)];
        ds.push(Some(Geometry::Point(Coord { x: i as f64, y: i as f64 / 2.0 })), values);
    }
    let mut project = rustgis_engine::Project::default();
    project.map_mut().add_dataset(ds);
    let path = dir.join("points.rgis");
    project.save(&path).unwrap();
    path
}

fn started(dir: &Dir) -> (Running, Client) {
    let running = Server::start(&options(&dir.0, Some(data(&dir.0)))).unwrap();
    let client = Client::of(&running);
    (running, client)
}

#[test]
fn the_sample_project_is_served_three_ways() {
    let dir = Dir::new("sample");
    let running = Server::start(&options(&dir.0, None)).unwrap();
    let c = Client::of(&running);
    let service = c.get(&format!("{SERVICE}?f=json")).json();
    let names: Vec<&str> = service["layers"].as_array().unwrap().iter().map(|l| l["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"Cities") && names.contains(&"Countries"), "{names:?}");
    for (at, name) in names.iter().enumerate() {
        let count = c.query(at, "where=1=1&returnCountOnly=true")["count"].as_u64().unwrap();
        // The reader RustGIS has for Esri's servers reads this one's answers.
        let pbf = c.get(&format!("{SERVICE}/{at}/query?where=1%3D1&outFields=*&f=pbf"));
        let page = esripbf::read_page(&pbf.body, name).unwrap();
        assert_eq!(page.dataset.features.len() as u64, count, "{name}");
        assert_eq!(page.losses, esripbf::Losses::default(), "{name}");
        let slug = name.to_lowercase().replace(' ', "-");
        let items = c.get(&format!("/ogc/collections/{slug}/items?limit=10000")).json();
        assert_eq!(items["numberReturned"].as_u64(), Some(count), "{name}");
        // The same places by either way, to a millionth of a degree.
        let mut far = 0f64;
        let id = |f: &Json| f["id"].as_u64().unwrap() as usize - 1;
        for f in items["features"].as_array().unwrap() {
            let g = rustgis_data::io::geometry_from_geojson(&f["geometry"]).unwrap();
            let (a, b) = (g.extent(), page.dataset.features.geometry(id(f)).unwrap().extent());
            far = far.max((a.min_x - b.min_x).abs()).max((a.max_y - b.max_y).abs());
        }
        assert!(far < 1e-6, "{name}: {far}");
    }
    let tile = c.get("/ogc/tiles/WebMercatorQuad/0/0/0");
    let tile = rustgis_tiles::mvt::decode(&tile.body).unwrap();
    assert_eq!(tile.layers.len(), names.len());
    assert!(tile.layers.iter().all(|l| !l.features.is_empty()));
    assert!(String::from_utf8(c.get("/").body).unwrap().contains("Connect"));
}

#[test]
fn queries_filter_order_page_and_sum() {
    let dir = Dir::new("query");
    let (_running, c) = started(&dir);
    let ids = |v: &Json| v["objectIds"].as_array().cloned().unwrap_or_default().len();
    for (rest, want) in [
        ("where=n > 4 AND name LIKE 'p1%25'&returnIdsOnly=true", 10),
        ("where=OBJECTID IN (1,2,99)&returnIdsOnly=true", 2),
        ("where=seen >= timestamp '2024-01-11 00:00:00'&returnIdsOnly=true", 10),
        ("where=1=1&geometry=0,0,5,5&returnIdsOnly=true", 6),
        ("geometry={\"xmin\":0,\"ymin\":0,\"xmax\":556597,\"ymax\":556597,\"spatialReference\":{\"wkid\":102100}}&returnIdsOnly=true", 5),
        ("geometry={\"rings\":[[[0,0],[0,9],[9,0],[0,0]]]}&returnIdsOnly=true", 7),
        ("objectIds=3,4&returnIdsOnly=true", 2),
    ] {
        let got = c.query(0, &rest.replace(' ', "%20").replace('>', "%3E"));
        assert_eq!(ids(&got), want, "{rest}: {got}");
    }
    let page = c.query(0, "where=1=1&outFields=n,ok,seen&orderByFields=n%20DESC&resultOffset=2&resultRecordCount=3&outSR=102100");
    let n: Vec<_> = page["features"].as_array().unwrap().iter().map(|f| f["attributes"]["n"].as_i64().unwrap()).collect();
    assert_eq!((n.as_slice(), &page["exceededTransferLimit"]), (&[17, 16, 15][..], &json!(true)));
    let first = &page["features"][0];
    assert_eq!((&first["attributes"]["ok"], &first["attributes"]["seen"]), (&json!(0), &json!(1_705_572_000_000_i64)));
    assert!((first["geometry"]["x"].as_f64().unwrap() - 17.0 * 111_319.490_793_273_57).abs() < 1e-3);
    let sums = json!([{"statisticType": "avg", "onStatisticField": "size", "outStatisticFieldName": "a"}, {"statisticType": "count", "onStatisticField": "n", "outStatisticFieldName": "c"}]);
    let sums = c.query(0, &format!("where=1=1&groupByFieldsForStatistics=ok&orderByFields=a&outStatistics={}", encode(&sums.to_string())));
    let rows: Vec<_> = sums["features"].as_array().unwrap().iter().map(|f| f["attributes"].clone()).collect();
    assert_eq!(rows, [json!({"ok": 1, "a": 9.5, "c": 10}), json!({"ok": 0, "a": 10.5, "c": 10})]);
    // What isn't supported is refused, not answered as if it weren't asked.
    for rest in [
        "where=nope=1",
        "where=1=1&having=x",
        "where=1=1&time=5",
        "geometry=1,2,3",
        "outFields=nope",
        "where=1=1&spatialRel=esriSpatialRelTouches&geometry=1,1",
        "f=kmz",
    ] {
        assert_eq!(c.query(0, rest)["error"]["code"], json!(400), "{rest}");
    }
}

#[test]
fn a_grid_asked_for_gives_the_same_places_in_json_and_pbf() {
    let dir = Dir::new("grid");
    let (_running, c) = started(&dir);
    for origin in ["upperLeft", "lowerLeft"] {
        let q = json!({"mode": "view", "originPosition": origin, "tolerance": 0.25, "extent": {"xmin": -10, "ymin": -10, "xmax": 30, "ymax": 30, "spatialReference": {"wkid": 4326}}});
        let rest = format!("where=n=7&quantizationParameters={}", encode(&q.to_string()));
        let v = c.query(0, &rest);
        let (t, g) = (&v["transform"], &v["features"][0]["geometry"]);
        let n = |v: &Json| v.as_f64().unwrap();
        let up = if origin == "upperLeft" { -1.0 } else { 1.0 };
        let at = (n(&t["translate"][0]) + 0.25 * n(&g["x"]), n(&t["translate"][1]) + up * 0.25 * n(&g["y"]));
        assert_eq!(at, (7.0, 3.5), "{origin}");
        let pbf = c.get(&format!("{SERVICE}/0/query?f=pbf&{rest}"));
        let page = esripbf::read_page(&pbf.body, "t").unwrap();
        assert_eq!(page.dataset.features.geometry(0).unwrap().extent().min_y, 3.5, "{origin}");
    }
}

#[test]
fn edits_are_made_tracked_and_there_after_a_restart() {
    let dir = Dir::new("edits");
    let (running, c) = started(&dir);
    let adds = json!([{"attributes": {"name": "new", "n": 100, "size": 1.0, "ok": 1, "seen": 1_704_067_200_000_i64, "zzz": 5}, "geometry": {"x": 1_113_194.907_932_735_7, "y": 0, "spatialReference": {"wkid": 102100}}}]);
    let updates = json!([{"attributes": {"objectid": 1, "name": "moved"}, "geometry": {"x": 9.25, "y": 8.5}}, {"attributes": {"OBJECTID": 2, "n": null}}]);
    let done = c.post(
        &format!("{SERVICE}/0/applyEdits"),
        &[("f", "json"), ("adds", &adds.to_string()), ("updates", &updates.to_string()), ("deletes", "5,6")],
    );
    let v = done.json();
    assert_eq!(v["addResults"][0]["objectId"], json!(21), "{v}");
    assert!(
        ["addResults", "updateResults", "deleteResults"].iter().all(|k| v[k]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["success"] == json!(true))),
        "{v}"
    );
    // The value for a field there is none of is said to be lost, by its code.
    assert_eq!(v["rustgisLosses"][0]["code"], json!("dropped.extra-attributes"));
    assert!(done.head.contains("X-RustGIS-Loss: dropped.extra-attributes"));
    let seen = |c: &Client| c.query(0, "where=OBJECTID IN (1,2,5,6,7,21)&outFields=*".replace(' ', "%20").as_str())["features"].clone();
    let before = seen(&c);
    assert_eq!(before.as_array().unwrap().len(), 4);
    assert_eq!((&before[0]["geometry"], &before[0]["attributes"]["Editor"]), (&json!({"x": 9.25, "y": 8.5}), &json!("anonymous")));
    assert_eq!(before[1]["attributes"]["n"], Json::Null);
    assert!((before[3]["geometry"]["x"].as_f64().unwrap() - 10.0).abs() < 1e-9);
    drop(running);
    let again = Server::start(&options(&dir.0, Some(dir.0.join("points.rgis")))).unwrap();
    let c = Client::of(&again);
    assert_eq!(seen(&c), before);
    // An id is never given twice, though the last feature is gone.
    c.post(&format!("{SERVICE}/0/deleteFeatures"), &[("objectIds", "21")]);
    let one = json!([{"attributes": {}, "geometry": {"x": 1, "y": 1}}]).to_string();
    assert_eq!(c.post(&format!("{SERVICE}/0/addFeatures"), &[("features", &one)]).json()["addResults"][0]["objectId"], json!(22));
}

#[test]
fn a_request_with_a_failure_leaves_nothing_behind() {
    let dir = Dir::new("rollback");
    let (_running, c) = started(&dir);
    let all = |c: &Client| c.query(0, "where=1=1&outFields=*")["features"].clone();
    let before = all(&c);
    let good = json!({"attributes": {"name": "x"}, "geometry": {"x": 1, "y": 1}});
    for bad in [
        json!({"attributes": {"n": "many"}, "geometry": {"x": 1, "y": 1}}),
        json!({"attributes": {"n": 3_000_000_000_i64}, "geometry": {"x": 1, "y": 1}}),
        json!({"attributes": {}}),
        json!({"attributes": {}, "geometry": {"rings": [[[0, 0], [0, 1], [1, 0], [0, 0]]]}}),
        json!({"attributes": {}, "geometry": {"x": 1e9, "y": 1}}),
        json!({"attributes": {"name": "x".repeat(300)}, "geometry": {"x": 1, "y": 1}}),
        json!({"attributes": 5, "geometry": {"x": 1, "y": 1}}),
        json!(null),
    ] {
        let form = [
            ("adds", json!([good, bad]).to_string()),
            ("updates", json!([{"attributes": {"OBJECTID": 3, "name": "y"}}]).to_string()),
            ("deletes", "4".to_string()),
        ];
        let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let v = c.post(&format!("{SERVICE}/0/applyEdits"), &form).json();
        assert_eq!(v["addResults"][0]["error"]["code"], json!(1003), "{bad}: {v}");
        assert_eq!(v["addResults"][1]["success"], json!(false), "{bad}");
        assert_eq!(all(&c), before, "{bad}");
    }
    // Asked not to roll back, the good ones are kept.
    let v = c
        .post(
            &format!("{SERVICE}/0/applyEdits"),
            &[("adds", &json!([good, {"attributes": {}}]).to_string()), ("rollbackOnFailure", "false")],
        )
        .json();
    assert_eq!((&v["addResults"][0]["success"], &v["addResults"][1]["success"]), (&json!(true), &json!(false)));
    assert_eq!(all(&c).as_array().unwrap().len(), 21);
}

#[test]
fn attachments_come_back_as_they_were_sent_and_never_as_a_page() {
    let dir = Dir::new("attachments");
    let (_running, c) = started(&dir);
    let send = |name: &str, kind: &str, bytes: &[u8]| {
        let mut body =
            format!("--B\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"{name}\"\r\nContent-Type: {kind}\r\n\r\n")
                .into_bytes();
        body.extend(bytes);
        body.extend(b"\r\n--B--\r\n");
        let mut request = format!("POST {SERVICE}/0/3/addAttachment?f=json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: multipart/form-data; boundary=B\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        request.extend(body);
        raw(c.at, &request).unwrap().json()["addAttachmentResult"]["objectId"].as_i64().unwrap()
    };
    let (image, page) = (send("é.png", "image/png", b"\x89PNG\r\n\x00\xff"), send("x.html", "text/html", b"<script>"));
    let got = c.get(&format!("{SERVICE}/0/3/attachments/{image}"));
    assert_eq!(got.body, b"\x89PNG\r\n\x00\xff");
    assert!(got.head.contains("Content-Type: image/png"));
    let got = c.get(&format!("{SERVICE}/0/3/attachments/{page}")).head;
    assert!(got.contains("Content-Type: application/octet-stream") && got.contains("Content-Disposition: attachment"), "{got}");
    assert_eq!(c.get(&format!("{SERVICE}/0/3/attachments?f=json")).json()["attachmentInfos"].as_array().unwrap().len(), 2);
    assert_eq!(
        c.get(&format!("{SERVICE}/0/queryAttachments?definitionExpression=1=1&f=json")).json()["attachmentGroups"][0]["parentObjectId"],
        json!(3)
    );
    c.post(&format!("{SERVICE}/0/3/deleteAttachments"), &[("attachmentIds", &image.to_string())]);
    assert_eq!(c.get(&format!("{SERVICE}/0/3/attachments/{image}")).json()["error"]["code"], json!(404));
    // They go with their feature.
    c.post(&format!("{SERVICE}/0/deleteFeatures"), &[("objectIds", "3")]);
    assert_eq!(c.get(&format!("{SERVICE}/0/queryAttachments?definitionExpression=1=1&f=json")).json()["attachmentGroups"], json!([]));
}

#[test]
fn a_replica_sends_its_edits_and_is_sent_the_others() {
    let dir = Dir::new("replica");
    let (_running, c) = started(&dir);
    let gid = |oid: usize| {
        c.query(0, &format!("objectIds={oid}&outFields=GlobalID"))["features"][0]["attributes"]["GlobalID"].as_str().unwrap().to_string()
    };
    let made = c
        .post(
            &format!("{SERVICE}/createReplica"),
            &[("layers", "0"), ("replicaName", "phone"), ("geometry", "0,0,10,10"), ("dataFormat", "json"), ("syncModel", "perLayer")],
        )
        .json();
    assert_eq!(made["layers"][0]["features"].as_array().unwrap().len(), 11, "{made}");
    let id = made["replicaID"].as_str().unwrap();
    // The office changes 1 and 2, deletes 3, moves 4 away and adds one inside and one outside.
    let (one, three, four) = (gid(1), gid(3), gid(4));
    let updates = json!([{"attributes": {"OBJECTID": 1, "name": "office", "n": 50}}, {"attributes": {"OBJECTID": 2, "name": "office"}}, {"attributes": {"OBJECTID": 4}, "geometry": {"x": 100, "y": 1}}]);
    let adds = json!([{"attributes": {"name": "in"}, "geometry": {"x": 1, "y": 1}}, {"attributes": {"name": "out"}, "geometry": {"x": 60, "y": 1}}]);
    c.post(&format!("{SERVICE}/0/applyEdits"), &[("updates", &updates.to_string()), ("adds", &adds.to_string()), ("deletes", "3")]);
    // The phone changes 1 too, and adds one of its own.
    let own = "{11111111-2222-4333-8444-555555555555}";
    let edits = json!([{"id": 0, "features": {"adds": [{"attributes": {"name": "phone", "GlobalID": own}, "geometry": {"x": 2, "y": 2}}], "updates": [{"attributes": {"GlobalID": one, "name": "phone"}}]}}]);
    let synced = c
        .post(
            &format!("{SERVICE}/synchronizeReplica"),
            &[("replicaID", id), ("edits", &edits.to_string()), ("syncDirection", "bidirectional")],
        )
        .json();
    let layer = &synced["edits"][0];
    assert_eq!((&layer["addResults"][0]["globalId"], &layer["updateResults"][0]["success"]), (&json!(own), &json!(true)), "{synced}");
    let names = |k: &str| {
        layer["features"][k].as_array().unwrap().iter().map(|f| f["attributes"]["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    // Its own feature isn't sent back; the feature both changed comes with both changes in it.
    assert_eq!((names("adds"), names("updates")), (vec!["in".to_string()], vec!["phone".to_string(), "office".to_string()]));
    assert_eq!(layer["features"]["updates"][0]["attributes"]["n"], json!(50));
    let mut gone: Vec<&str> = layer["features"]["deleteIds"].as_array().unwrap().iter().map(|g| g.as_str().unwrap()).collect();
    gone.sort_unstable();
    let mut want = [three.as_str(), four.as_str()];
    want.sort_unstable();
    assert_eq!(gone, want);
    assert_eq!(synced["rustgisLosses"][0]["code"], json!("dropped.value"), "a conflict is said");
    // Nothing is left to say the next time.
    let next = c.post(&format!("{SERVICE}/synchronizeReplica"), &[("replicaID", id)]).json();
    assert_eq!(next["edits"][0]["features"], json!({"adds": [], "updates": [], "deleteIds": []}), "{next}");
    assert_eq!(c.post(&format!("{SERVICE}/unRegisterReplica"), &[("replicaID", id)]).json(), json!({"success": true}));
    assert_eq!(c.post(&format!("{SERVICE}/synchronizeReplica"), &[("replicaID", id)]).json()["error"]["code"], json!(400));
    // The format Field Maps takes offline is refused by name.
    let refused = c.post(&format!("{SERVICE}/createReplica"), &[("layers", "0"), ("dataFormat", "sqlite")]).json();
    assert!(refused["error"]["details"][0].as_str().unwrap().contains("Field Maps"), "{refused}");
}

#[test]
fn accounts_and_permissions_decide_who_reads_and_edits() {
    let dir = Dir::new("accounts");
    let project = data(&dir.0);
    let db = dir.0.join("server.sqlite").to_string_lossy().into_owned();
    // Made as an operator makes them, but for the password, which comes from standard input.
    drop(Server::start(&options(&dir.0, Some(project.clone()))).unwrap());
    let hash = "pbkdf2-sha256$1$c2FsdA==$Eg+2z/z4syxD5yJSVsT4N6hlSMkszDVICAWYfLcL4Xs=";
    let store = rusqlite::Connection::open(&db).unwrap();
    for (name, role) in [("ann", "editor"), ("bob", "viewer")] {
        store.execute("INSERT INTO users VALUES(?1, ?2, ?3, 1)", [name, hash, role]).unwrap();
    }
    let running = Server::start(&options(&dir.0, Some(project))).unwrap();
    let mut c = Client::of(&running);
    let token = |c: &Client, name: &str, password: &str| {
        c.post("/arcgis/tokens/generateToken", &[("username", name), ("password", password), ("f", "json")]).json()
    };
    // With accounts, no one is let in without one.
    assert_eq!(c.query(0, "where=1=1")["error"]["code"], json!(499));
    assert_eq!(c.get("/ogc").status, 401);
    assert_eq!(token(&c, "ann", "wrong")["error"]["code"], json!(401));
    let (ann, bob) = (token(&c, "ann", "password"), token(&c, "bob", "password"));
    let (ann, bob) = (ann["token"].as_str().unwrap_or_else(|| panic!("{ann}")), bob["token"].as_str().unwrap());
    let add = |c: &Client, t: &str| {
        c.post(
            &format!("{SERVICE}/0/addFeatures"),
            &[("token", t), ("features", &json!([{"attributes": {}, "geometry": {"x": 1, "y": 1}}]).to_string())],
        )
        .json()
    };
    assert_eq!(add(&c, bob)["error"]["code"], json!(403));
    assert_eq!(add(&c, ann)["addResults"][0]["success"], json!(true));
    assert_eq!(c.query(0, &format!("objectIds=21&outFields=Creator&token={bob}"))["features"][0]["attributes"]["Creator"], json!("ann"));
    assert_eq!(c.query(0, "where=1=1&token=nonsense")["error"]["code"], json!(498));
    assert_eq!(c.get(&format!("{SERVICE}/0?f=json&token={bob}")).json()["capabilities"], json!("Query,Sync,ChangeTracking"));
    // A permission is more than a role, at once and without a restart.
    rustgis_server::run(&["permit", "points", "bob", "none", "--db", &db].map(String::from)).unwrap();
    assert_eq!(c.query(0, &format!("where=1=1&token={bob}"))["error"]["code"], json!(403));
    c.header = "Authorization: Basic YW5uOnBhc3N3b3Jk\r\n".into();
    assert_eq!(c.get("/ogc/collections/points/items").status, 200);
    // A password in an address is refused, whatever it is.
    assert_eq!(c.post("/arcgis/tokens/generateToken?username=ann&password=password", &[]).json()["error"]["code"], json!(405));
}

#[test]
fn a_page_of_another_site_can_neither_write_nor_pass_for_this_one() {
    let dir = Dir::new("sites");
    let (_running, mut c) = started(&dir);
    let add = |c: &Client| c.post(&format!("{SERVICE}/0/addFeatures"), &[("features", "[]")]).status;
    c.header = "Origin: http://localhost\r\n".into();
    assert_eq!(add(&c), 200);
    c.header = "Origin: https://evil.example\r\n".into();
    assert_eq!(add(&c), 403);
    assert!(!c.get("/ogc").head.contains("Access-Control-Allow-Origin"));
    let other = raw(c.at, b"GET /ogc HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n").unwrap();
    assert_eq!(other.status, 403);
    // An edit by a link isn't made either.
    assert_eq!(c.get(&format!("{SERVICE}/0/deleteFeatures?where=1=1")).json()["error"]["code"], json!(405));
}

#[test]
fn the_project_with_its_edits_goes_back_to_a_file() {
    let dir = Dir::new("export");
    let (running, c) = started(&dir);
    c.post(
        &format!("{SERVICE}/0/applyEdits"),
        &[("updates", &json!([{"attributes": {"OBJECTID": 1, "name": "changed"}}]).to_string()), ("deletes", "2")],
    );
    drop(running);
    let project = dir.0.join("points.rgis").to_string_lossy().into_owned();
    let (to, db) = (dir.0.join("out.rgis"), dir.0.join("server.sqlite").to_string_lossy().into_owned());
    let args = ["export", &to.to_string_lossy(), &project, "--db", &db].map(String::from);
    rustgis_server::run(&args).unwrap();
    let saved = rustgis_engine::Project::load(&to).unwrap();
    let ds = &saved.map().layers[0].dataset;
    assert_eq!((ds.features.len(), ds.fields.len()), (19, 5));
    assert_eq!(ds.features.value(0, ds.fields.iter().position(|f| f.name == "name").unwrap()).as_str(), Some("changed"));
    assert!(rustgis_server::run(&args).unwrap_err().contains("exists already"));
    // Edits made to one version of the data aren't put on another.
    let text = std::fs::read_to_string(&project).unwrap().replace("p7", "q7");
    std::fs::write(&project, text).unwrap();
    assert!(Server::start(&options(&dir.0, Some(PathBuf::from(&project)))).err().unwrap().contains("has changed"));
}

#[test]
fn hostile_requests_are_answered_or_dropped_and_the_server_goes_on() {
    let dir = Dir::new("hostile");
    let (_running, c) = started(&dir);
    let whole = format!(
        "POST {SERVICE}/0/applyEdits?f=json HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 40\r\n\r\nadds=[{{\"geometry\":{{\"x\":1}}}}]&updates=[[[["
    );
    for cut in (0..whole.len()).step_by(7) {
        raw(c.at, &whole.as_bytes()[..cut]);
    }
    for head in [
        "Content-Length: 99999999999\r\n",
        "Content-Length: -1\r\n",
        "Content-Length: 5\r\nContent-Length: 6\r\n",
        "Transfer-Encoding: chunked\r\nContent-Length: 5\r\n",
        "Transfer-Encoding: gzip\r\n",
        &format!("X: {}\r\n", "y".repeat(70_000)),
    ] {
        let got = raw(c.at, format!("POST /ogc HTTP/1.1\r\nHost: localhost\r\n{head}\r\n").as_bytes());
        assert!(got.is_none_or(|a| a.status >= 400), "{}", &head[..20.min(head.len())]);
    }
    let chunks = format!(
        "POST {SERVICE}/0/query HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nwhere\r\n4;x=y\r\n=1=1\r\n16\r\n&returnCountOnly=true&\r\n0\r\n\r\n"
    );
    assert_eq!(raw(c.at, chunks.as_bytes()).unwrap().json()["count"], json!(20));
    let deep = "[".repeat(5000);
    let clause = "(".repeat(5000);
    for rest in [
        format!("geometry={deep}"),
        format!("geometry={}", encode(&format!("{{\"rings\":{deep}"))),
        format!("where={clause}"),
        "where=name%20LIKE%20'%25%25%25%25%25%25%25%25a%25%25%25%25'".into(),
        "resultOffset=99999999999999999999".into(),
        "resultOffset=18446744073709551615&resultRecordCount=18446744073709551615".into(),
        "objectIds=9223372036854775807,-9223372036854775808".into(),
        "quantizationParameters=%7B%22tolerance%22%3A1e-300%7D&where=1=1".into(),
        "quantizationParameters=%7B%22tolerance%22%3A1e-300%7D&where=1=1&f=pbf".into(),
        "outSR=999999999".into(),
        "geometry=NaN,NaN,inf,inf".into(),
        "geometryPrecision=-400&where=1=1".into(),
        "outStatistics=%5B%7B%7D%5D".into(),
        "%00%ff%=%&&&=".into(),
    ] {
        let a = c.get(&format!("{SERVICE}/0/query?{rest}"));
        assert!(a.status < 500 && a.head.contains("HTTP/1.1 200"), "{}", &rest[..rest.len().min(80)]);
        assert_ne!(serde_json::from_slice::<Json>(&a.body).ok().and_then(|v| v["error"]["code"].as_i64()), Some(500), "{rest}");
    }
    for path in [
        "/ogc/collections/points/items/-1",
        "/ogc/tiles/WebMercatorQuad/99/0/0",
        "/ogc/collections/points/items?bbox=1,2",
        "/%2e%2e/%2e%2e/etc/passwd",
        "//////",
        "/arcgis/rest/services/Test/FeatureServer/99999999999999999999",
    ] {
        assert!(c.get(path).status < 500, "{path}");
    }
    let edits = [
        ("adds", format!("[{{\"geometry\":{{\"paths\":{deep}")),
        ("updates", "[1,\"x\",null,[]]".into()),
        ("deletes", "[{}]".into()),
        ("attachments", "{\"adds\":[{}]}".into()),
    ];
    for (k, v) in &edits {
        let got = c.post(&format!("{SERVICE}/0/applyEdits"), &[(k, v)]).json();
        assert!(got["error"]["code"] == json!(400) || got["updateResults"][0]["success"] == json!(false), "{k}: {got}");
    }
    assert_eq!(c.query(0, "where=1=1&returnCountOnly=true")["count"], json!(20));
}

#[test]
fn a_layers_rules_hold_and_a_shared_corner_stays_shared() {
    use rustgis_map::design::{AttributeRule, Domain, DomainKind, RuleKind};
    let dir = Dir::new("rules");
    let square = |x: f64| -> Vec<Coord> {
        [(0.0, 0.0), (0.0, 100.0), (100.0, 100.0), (100.0, 0.0), (0.0, 0.0)]
            .iter()
            .map(|c| Coord { x: x + c.0, y: 5_000_000.123 + c.1 })
            .collect()
    };
    let fields = vec![Field::new("zone", FieldType::Text), Field::new("n", FieldType::Integer), Field::new("twice", FieldType::Integer)];
    let mut ds = Dataset::new("parcels", GeometryType::Polygon, fields);
    ds.held_in = rustgis_data::raster::Crs::Epsg(32633);
    ds.push(Some(Geometry::Polygon(vec![vec![square(500_000.456)]])), vec![Value::Text("A".into()), Value::Int(1), Value::Int(2)]);
    let mut project = rustgis_engine::Project::default();
    let id = project.map_mut().add_dataset(ds);
    let design = &mut project.map_mut().layer_mut(id).unwrap().design;
    design.domains.push(Domain {
        field: "zone".into(),
        kind: DomainKind::Coded(vec![(Value::Text("A".into()), "Homes".into()), (Value::Text("B".into()), "Shops".into())]),
    });
    let rule = |name: &str, kind, field: &str, expression: &str| AttributeRule {
        name: name.into(),
        kind,
        field: field.into(),
        expression: expression.into(),
    };
    design.rules.push(rule("double", RuleKind::Calculation, "twice", "n * 2"));
    design.rules.push(rule("positive", RuleKind::Constraint, "", "n > 0"));
    let path = dir.0.join("rules.rgis");
    project.save(&path).unwrap();
    let running = Server::start(&options(&dir.0, Some(path))).unwrap();
    let c = Client::of(&running);
    assert_eq!(
        c.get(&format!("{SERVICE}/0?f=json")).json()["fields"][0]["domain"]["codedValues"][1],
        json!({"name": "Shops", "code": "B"})
    );
    // A neighbour drawn from the corners a client was given, in the layer's own system.
    let own = |c: &Client| c.query(0, "where=1=1&outFields=*")["features"].clone();
    let ring = own(&c)[0]["geometry"]["rings"][0].as_array().unwrap().clone();
    let right: Vec<&Json> = ring.iter().filter(|p| p[0].as_f64() > ring[0][0].as_f64().map(|x| x + 50.0)).collect();
    let (a, b) = (right[0], right[1]);
    let far = |p: &Json| json!([p[0].as_f64().unwrap() + 80.0, p[1]]);
    let next = json!({"rings": [[a, far(a), far(b), b, a]], "spatialReference": {"wkid": 32633}});
    let add = |zone: &str, n: i64| {
        c.post(
            &format!("{SERVICE}/0/addFeatures"),
            &[("features", &json!([{"attributes": {"zone": zone, "n": n}, "geometry": next}]).to_string())],
        )
        .json()["addResults"][0]
            .clone()
    };
    assert_eq!(add("C", 1)["success"], json!(false), "a code the domain doesn't have");
    assert_eq!(add("B", -1)["success"], json!(false), "a value the rule refuses");
    assert_eq!(add("B", 7)["success"], json!(true));
    let all = c.query(0, "where=1=1&outFields=*")["features"].clone();
    assert_eq!(all[1]["attributes"]["twice"], json!(14), "the rule's own value");
    let corners =
        |f: &Json| f["geometry"]["rings"][0].as_array().unwrap().iter().map(|p| p.to_string()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(corners(&all[0]).intersection(&corners(&all[1])).count(), 2, "to the last digit: {all}");
}

#[test]
fn many_clients_edit_at_once_and_every_edit_is_kept() {
    let dir = Dir::new("many");
    let (_running, c) = started(&dir);
    std::thread::scope(|s| {
        for t in 0..8 {
            let c = &c;
            std::thread::Builder::new()
                .spawn_scoped(s, move || {
                    for i in 0..10 {
                        let one = json!([{"attributes": {"n": t * 100 + i}, "geometry": {"x": t, "y": i}}]).to_string();
                        assert_eq!(
                            c.post(&format!("{SERVICE}/0/addFeatures"), &[("features", &one)]).json()["addResults"][0]["success"],
                            json!(true)
                        );
                        let page = c.query(0, "where=1=1&returnCountOnly=true");
                        assert!(page["count"].as_u64().unwrap() > 20);
                    }
                })
                .unwrap();
        }
    });
    let v = c.query(0, "where=1=1&returnDistinctValues=true&outFields=OBJECTID&returnGeometry=false");
    assert_eq!(v["features"].as_array().unwrap().len(), 100);
}

#[test]
fn what_everyone_may_do_is_as_the_operator_says() {
    let dir = Dir::new("anonymous");
    let mut o = options(&dir.0, Some(data(&dir.0)));
    o.anonymous = Some(Access::Read);
    let running = Server::start(&o).unwrap();
    let c = Client::of(&running);
    assert_eq!(c.query(0, "where=1=1&returnCountOnly=true")["count"], json!(20));
    assert_eq!(c.post(&format!("{SERVICE}/0/deleteFeatures"), &[("where", "1=1")]).json()["error"]["code"], json!(499));
}
