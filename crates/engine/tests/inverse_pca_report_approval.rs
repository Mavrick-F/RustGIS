//! Inverse PCA's `pca_report` is text that may name the report table it reads, so an approval
//! binds what that name reads as it binds a layer (#5394). Its own process: the tool list given
//! here is process-wide.
#![cfg(feature = "geolibre")]
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test")]

use std::sync::{Arc, Once};

use rustgis_data::{Dataset, GeometryType};
use rustgis_engine::Session;
use rustgis_engine::policy::{Call, Effects, Outcome, Permit, Revocation, Scope};
use rustgis_engine::project::Project;
use serde_json::{Value, json};

struct Live;
impl Revocation for Live {
    fn allows(&self, _: Effects) -> bool {
        true
    }
}

/// A session whose tool list holds Inverse PCA.
fn session() -> Session {
    static INIT: Once = Once::new();
    let s = Session::new(Project::default());
    INIT.call_once(|| {
        let manifests = json!([{"id": "inverse_pca", "display_name": "Inverse PCA", "category": "Raster", "params": [
            {"name": "inputs", "io_role": "input", "data_kind": "raster", "required": true, "schema": {"cardinality": "multiple"}},
            {"name": "pca_report", "io_role": "input", "data_kind": "json", "required": true,
             "schema": {"kind": "input", "mode": "existing", "dataset": {"kind": "json"}, "cardinality": "single"}},
            {"name": "output", "io_role": "output", "data_kind": "raster", "schema": {"kind": "output"}},
        ]}]);
        rustgis_geolibre::set_manifests(&manifests.to_string()).unwrap();
    });
    s
}

fn inverse(report: &str) -> Value {
    json!({"tool": "geolibre:inverse_pca", "params": {"inputs": "a;b", "pca_report": report}})
}

fn scope() -> Scope {
    Scope::assistant(5394, Arc::new(Live))
}

fn approve(s: &mut Session, call: &Call) -> Permit {
    match s.review(&scope(), call) {
        Outcome::NeedsApproval(p) => p.allow(),
        Outcome::Allowed => panic!("a GeoLibre tool asks"),
        Outcome::Refused(e) => panic!("{e}"),
    }
}

/// The approved run's failure: with no runner here it always fails, at the tool once admitted.
fn run(s: &mut Session, call: &Call, permit: Permit) -> String {
    s.run_permitted(scope(), permit, call).unwrap_err().to_string()
}

/// Whether the failure is the approval's refusal of what the step reads.
fn refused(error: &str) -> bool {
    ["changed since you approved it", "changed since approval", "was not made by this run", "was not produced by its approved tool"]
        .iter()
        .any(|phrase| error.contains(phrase))
}

fn table(name: &str) -> Dataset {
    Dataset::new(name, GeometryType::None, Vec::new())
}

/// Renaming makes no new table, so only the name's binding tells that another one now has it:
/// whether it was there when asked or not, and for a name that starts like JSON.
#[test]
fn a_report_renamed_after_approval_is_refused() {
    let mut s = session();
    for name in ["PC report", "{PC} report"] {
        for there in [true, false] {
            s.project.tables.clear();
            let first = s.project.add_table(table(if there { name } else { "first" }));
            let second = s.project.add_table(table("second"));
            let call = Call::command("gp.run", inverse(name));
            let permit = approve(&mut s, &call);
            for t in &mut s.project.tables {
                t.dataset.name = match t.id {
                    id if id == second => name.into(),
                    id if id == first => "first".into(),
                    _ => continue,
                };
            }
            let error = run(&mut s, &call, permit);
            assert!(error.contains("changed since you approved it"), "{name} {there}: {error}");
        }
    }
}

/// The report's own JSON names nothing, whatever the project holds.
#[test]
fn a_report_given_as_json_binds_nothing() {
    let mut s = session();
    let call = Call::command("gp.run", inverse(r#"{"eigenvectors": [[1]]}"#));
    let permit = approve(&mut s, &call);
    let error = run(&mut s, &call, permit);
    assert!(!refused(&error), "{error}");
}

/// What a script's earlier step loads or renames to the name is what the approved run may read.
#[test]
fn a_report_an_approved_script_loads_or_renames_is_read() {
    let layer = |name: &str| json!({"fileName": "report.csv", "text": "lon,lat,component\n1,2,1\n", "name": name});
    let rows = |name: &str| json!({"fileName": "report.csv", "text": "component\n1\n", "name": name});
    let rename = json!({"layer": "old", "name": "X"});
    let mut wrong = Vec::new();
    for (what, held, step) in [
        ("loaded as a layer", None, format!("layer.addDataText {}", layer("X"))),
        ("loaded as a table", None, format!("layer.addDataText {}", rows("X"))),
        ("renamed", None, format!("layer.rename {rename}")),
        ("renamed over a table's name", Some("X"), format!("layer.rename {rename}")),
    ] {
        let mut s = session();
        s.run("layer.addDataText", &layer("old")).unwrap();
        if let Some(name) = held {
            s.project.add_table(table(name));
        }
        let script = format!("{step}\ngp.run {}", inverse("X"));
        let call = Call::command("script.run", json!({"script": script}));
        let permit = approve(&mut s, &call);
        let error = run(&mut s, &call, permit);
        // The script's failure is its last step's: the first ran, and the second was admitted.
        if refused(&error) || !error.starts_with("line 2") {
            wrong.push(format!("{what}: {error}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A name nothing has when asked is bound too: only the run's own steps may give it something.
#[test]
fn a_name_with_no_report_yet_is_only_met_by_the_run_itself() {
    let mut s = session();
    for name in ["PC report", "{PC} report"] {
        let call = Call::command("gp.run", inverse(name));
        let permit = approve(&mut s, &call);
        let error = run(&mut s, &call, permit);
        assert!(error.contains("the planned dataset was not made by this run"), "{name}: {error}");
    }
}
