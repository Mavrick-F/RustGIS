//! `ee.signIn` with a service account's key, for scripts and the command line (#3368).

use super::*;

const SA: &str = "ee-reader@my-ee-project.iam.gserviceaccount.com";

/// A service account key file's text with an RSA key made for this test (no real key is used),
/// and the key's base64.
fn key_file() -> (String, String) {
    use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
    use base64::Engine;
    let pair = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
    let der = AsDer::<Pkcs8V1Der>::as_der(&pair).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
    let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
    let text = json!({"type": "service_account", "project_id": "my-ee-project", "private_key_id": "0123456789abcdef", "private_key": pem, "client_email": SA, "token_uri": "https://oauth2.googleapis.com/token"});
    (text.to_string(), b64)
}

/// Writes a key file of this test's own in the temporary folder.
fn written(name: &str, text: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("rustgis-ee-cmd-{}-{name}.json", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

/// serviceAccountKey is refused with what it takes, and beside the browser's parameters; null is
/// no key. A file that isn't a service account's key is refused naming it, before any request.
#[test]
fn a_service_account_key_is_refused_with_what_it_takes() {
    let _turn = one_at_a_time();
    let project = "my-ee-project";
    let key = "[error.invalid-parameter] serviceAccountKey is the path of a Google service account's JSON key file (text)";
    for junk in [json!(false), json!(7), json!(["k.json"]), json!(""), json!(" \t ")] {
        assert_eq!(refusal(json!({"project": project, "serviceAccountKey": junk})), key, "{junk}");
    }
    let client = "[error.missing-parameter] clientId is the client ID of a Desktop app OAuth client in your Google Cloud project (text, ending in .apps.googleusercontent.com), or give serviceAccountKey, the path of a service account's JSON key file, to sign in without a browser";
    assert_eq!(refusal(json!({"project": project, "serviceAccountKey": null})), client);
    let both = "[error.invalid-parameter] serviceAccountKey signs in without the browser: leave out clientId, clientSecret and port, which are the browser's sign-in";
    for extra in ["clientId", "clientSecret", "port"] {
        let mut p = json!({"project": project, "serviceAccountKey": "k.json"});
        p[extra] = json!("1");
        assert_eq!(refusal(p), both, "{extra}");
    }
    let bad_project = refusal(json!({"project": "P", "serviceAccountKey": "k.json"}));
    assert!(bad_project.starts_with("[error.invalid-parameter] project isn't a Google Cloud project ID"), "{bad_project}");
    let path = written("user", r#"{"type": "authorized_user", "refresh_token": "1//secret-refresh"}"#);
    let err = refusal(json!({"project": project, "serviceAccountKey": format!(" {} ", path.display())}));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(err, format!("{} isn't a service account key: its type isn't service_account", path.display()));
    assert!(ee_auth::signed_in().is_none());
}

/// A service account's key signs in at once, for the project given: the token request goes to the
/// token endpoint, the session says whose it is, the key's text reaches no result, status or
/// notice, and a sign-out forgets it without revoking it.
#[test]
fn a_service_account_key_signs_in_without_the_browser() {
    let _turn = one_at_a_time();
    let _ = ee_auth::sign_out();
    let (text, b64) = key_file();
    let path = written("signs-in", &text);
    let (base, asked) = earth_engine("200 OK", r#"{"access_token": "sa-token", "expires_in": 3599, "token_type": "Bearer"}"#);
    ee_maps::set_test_api(Some(&base));
    let mut s = Session::new(crate::Project::default());
    let signed = s.run("ee.signIn", &json!({"project": "my-ee-project", "serviceAccountKey": path.display().to_string()}));
    let request = asked.recv().unwrap();
    let kept = status();
    let out = s.run("ee.signOut", &json!({}));
    let after = status();
    ee_maps::set_test_api(None);
    std::fs::remove_file(&path).unwrap();
    let signed = signed.unwrap();
    assert_eq!((signed["state"].as_str(), signed["project"].as_str()), (Some("signedIn"), Some("my-ee-project")));
    assert_eq!(signed["session"]["kind"], "serviceAccount");
    assert_eq!(signed["session"]["account"], SA);
    assert_eq!(signed["session"]["renews"], true);
    assert_eq!(kept["session"], signed["session"]);
    assert_eq!(kept["signIn"], json!({"state": "signedIn", "project": "my-ee-project"}));
    let (head, body) = request.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("POST /token HTTP/1.1"), "{head}");
    assert!(body.starts_with("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=ey"), "{body}");
    let out = out.unwrap();
    assert_eq!(out["signOut"], json!({"state": "notRevoked", "note": NOT_REVOKED}));
    assert_eq!(after["signOut"], out["signOut"]);
    assert_eq!(out["signedOut"], true);
    assert!(ee_auth::signed_in().is_none());
    let shown = format!("{signed} {kept} {after} {out} {:?}", s.notices);
    for secret in [&b64[..40], &b64[b64.len() - 40..], "PRIVATE KEY", "sa-token", "0123456789abcdef"] {
        assert!(!shown.contains(secret), "{secret}: {shown}");
    }
}

/// The sign-out forgets what was read with a session, with or without one kept, and doesn't keep
/// what answers after it. The tiles' cache is process-wide, so this runs in an instance of its own.
#[test]
fn a_sign_out_forgets_what_was_read() {
    if crate::tests::isolate_process_test("cmd::ee::tests::service::a_sign_out_forgets_what_was_read") {
        return;
    }
    use crate::render::rustgis_tiles::cache;
    static PARKED: std::sync::Mutex<Vec<cache::Done>> = std::sync::Mutex::new(Vec::new());
    cache::set_fetcher(|url, done| {
        if url.ends_with("late.json") {
            PARKED.lock().unwrap().push(done);
        } else {
            done(Ok(b"{}".to_vec()));
        }
    });
    let (read, late) = ("https://ee-sign-out.test/read.json", "https://ee-sign-out.test/late.json");
    let mut s = Session::new(crate::Project::default());
    let _ = cache::get(read, cache::Want::Json);
    let _ = cache::get(late, cache::Want::Json);
    assert!(cache::peek(read).is_some());
    assert_eq!(s.run("ee.signOut", &json!({})).unwrap()["signedOut"], false);
    assert!(cache::peek(read).is_none(), "what was read is still cached");
    let done = PARKED.lock().unwrap().pop().unwrap();
    done(Ok(b"{}".to_vec()));
    assert!(cache::peek(late).is_none(), "an answer asked for before the sign-out was kept");
}

/// Signing in again, maybe with another account for the same project, forgets what the first
/// sign-in read. Run in an instance of its own, as above.
#[test]
fn a_second_sign_in_forgets_what_the_first_read() {
    if crate::tests::isolate_process_test("cmd::ee::tests::service::a_second_sign_in_forgets_what_the_first_read") {
        return;
    }
    use crate::render::rustgis_tiles::cache;
    cache::set_fetcher(|_, done| done(Ok(b"{}".to_vec())));
    let path = written("again", &key_file().0);
    let p = json!({"project": "my-ee-project", "serviceAccountKey": path.display().to_string()});
    let mut s = Session::new(crate::Project::default());
    let sign_in = |s: &mut Session| {
        let (base, _asked) = earth_engine("200 OK", r#"{"access_token": "sa-token", "expires_in": 3599}"#);
        ee_maps::set_test_api(Some(&base));
        s.run("ee.signIn", &p)
    };
    let first = sign_in(&mut s);
    let read = "https://ee-sign-in-again.test/read.json";
    let _ = cache::get(read, cache::Want::Json);
    let kept = cache::peek(read).is_some();
    let second = sign_in(&mut s);
    std::fs::remove_file(&path).unwrap();
    first.unwrap();
    second.unwrap();
    assert!(kept);
    assert!(cache::peek(read).is_none(), "what the first sign-in read is still cached");
}

/// Why the last renewal failed is shown with the session, and nothing when none did.
#[test]
fn the_status_says_why_a_renewal_failed() {
    let info = |renewal_error: Option<&str>| ee_auth::Info {
        project: "my-ee-project".into(),
        expires_at: 4_102_444_800,
        renews: true,
        expired: false,
        account: Some(SA.into()),
        renewal_error: renewal_error.map(str::to_string),
    };
    let why = "/keys/k.json now holds another service account's key: sign in again (ee.signIn)";
    assert_eq!(session_of(info(Some(why)))["renewalError"], why);
    assert!(session_of(info(None)).get("renewalError").is_none());
}

/// Hold the prepared result until the intervening command has run, just as the UI does.
fn check_pending_service_sign_in(command: &str) {
    let _turn = one_at_a_time();
    let _ = ee_auth::sign_out();
    let path = written("pending", &key_file().0);
    let mut s = Session::new(crate::Project::default());
    let ask = |s: &mut Session, project| {
        crate::cmd::reads::read_ahead(s, "ee.signIn", &json!({"project": project, "serviceAccountKey": path})).unwrap()
    };
    let token_server = || earth_engine("200 OK", r#"{"access_token":"test-access","expires_in":3599}"#);
    let run = |ahead: crate::cmd::reads::ReadAhead, base: &str| {
        ee_maps::set_test_api(Some(base));
        let result = ahead.run(&crate::analysis::control::Control::stoppable());
        ee_maps::set_test_api(None);
        result.unwrap()
    };
    let expect_token = |asked: &std::sync::mpsc::Receiver<String>| {
        assert!(asked.recv_timeout(std::time::Duration::from_secs(5)).unwrap().starts_with("POST /token "));
    };
    s.run("ee.signOut", &json!({})).unwrap();
    let old = ask(&mut s, "old-ee-project");
    let queued = (command == "queued").then(|| ask(&mut s, "new-ee-project"));
    let (base, asked) = token_server();
    let old = run(old, &base);
    if queued.is_some() {
        assert!(matches!(asked.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)), "the stale request must not ask for a token");
    } else {
        expect_token(&asked);
    }
    match command {
        "newer" => {
            let (base, asked) = token_server();
            let newer = run(ask(&mut s, "new-ee-project"), &base);
            expect_token(&asked);
            crate::cmd::reads::read_land(&mut s, newer).unwrap();
        }
        "queued" => {}
        "map.new" => {
            s.run(command, &json!({"name": "Other"})).unwrap();
        }
        _ => {
            s.run(command, &json!({})).unwrap();
        }
    }
    let old = crate::cmd::reads::read_land(&mut s, old);
    if command == "map.new" {
        assert_eq!(old.unwrap()["project"], "old-ee-project");
    } else {
        assert!(old.unwrap_err().contains("cancelled or replaced"), "{command}");
        let current = ee_auth::signed_in().map(|info| info.project);
        assert_eq!(current.as_deref(), (command == "newer").then_some("new-ee-project"), "{command}");
    }
    if let Some(queued) = queued {
        let newer = run(queued, &base);
        expect_token(&asked);
        crate::cmd::reads::read_land(&mut s, newer).unwrap();
        assert_eq!(ee_auth::signed_in().unwrap().project, "new-ee-project");
    }
    s.run("ee.signOut", &json!({})).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn pending_service_sign_in_sign_out() {
    check_pending_service_sign_in("ee.signOut");
}

#[test]
fn pending_service_sign_in_cancel() {
    check_pending_service_sign_in("ee.cancelSignIn");
}

#[test]
fn pending_service_sign_in_newer() {
    check_pending_service_sign_in("newer");
}

#[test]
fn pending_service_sign_in_queued() {
    check_pending_service_sign_in("queued");
}

#[test]
fn pending_service_sign_in_map_switch() {
    check_pending_service_sign_in("map.new");
}

/// `ee.status` tells of a key's sign-in from when it is asked for, beside the session still kept:
/// under way, failed with why, or cancelled when its work is dropped before it ran.
#[test]
fn the_status_tells_of_a_service_sign_in_under_way() {
    let _turn = one_at_a_time();
    let _ = ee_auth::sign_out();
    let path = written("status", &key_file().0);
    let mut s = Session::new(crate::Project::default());
    let ask = |s: &mut Session, project: &str, path: &std::path::Path| {
        crate::cmd::reads::read_ahead(s, "ee.signIn", &json!({"project": project, "serviceAccountKey": path})).unwrap()
    };
    let run = |ahead: crate::cmd::reads::ReadAhead| ahead.run(&crate::analysis::control::Control::stoppable()).unwrap();
    let told = || (status()["signIn"].clone(), status()["session"]["project"].clone());

    let first = ask(&mut s, "first-ee-project", &path);
    assert_eq!(told(), (json!({"state": "pending", "project": "first-ee-project"}), Value::Null));
    let (base, _asked) = earth_engine("200 OK", r#"{"access_token":"test-access","expires_in":3599}"#);
    ee_maps::set_test_api(Some(&base));
    let first = run(first);
    ee_maps::set_test_api(None);
    crate::cmd::reads::read_land(&mut s, first).unwrap();
    assert_eq!(told(), (json!({"state": "signedIn", "project": "first-ee-project"}), json!("first-ee-project")));

    let missing = path.with_extension("missing");
    let failing = ask(&mut s, "other-ee-project", &missing);
    assert_eq!(told(), (json!({"state": "pending", "project": "other-ee-project"}), json!("first-ee-project")));
    let failing = run(failing);
    let why = crate::cmd::reads::read_land(&mut s, failing).unwrap_err();
    // Its caller is told the file's path; the status, which any command may read, isn't.
    let shown = missing.display().to_string();
    assert!(why.contains(&shown), "{why}");
    assert_eq!(told(), (json!({"state": "failed", "error": why.replace(&shown, "the key file")}), json!("first-ee-project")));
    assert!(!status().to_string().contains(&shown));

    drop(ask(&mut s, "other-ee-project", &path));
    assert_eq!(told(), (json!({"state": "failed", "error": "the sign-in was cancelled"}), json!("first-ee-project")));

    // One replaced by a newer one says nothing of its own.
    let old = ask(&mut s, "old-ee-project", &path);
    let newer = ask(&mut s, "new-ee-project", &path);
    drop(old);
    assert_eq!(told().0, json!({"state": "pending", "project": "new-ee-project"}));
    drop(newer);
    s.run("ee.signOut", &json!({})).unwrap();
    std::fs::remove_file(path).unwrap();
}
