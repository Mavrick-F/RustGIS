//! `raster.gcpFit` with `compare`: the transformations listed, their residuals and the leave-one-out (#6503).

use super::*;

/// #6503: The comparison fits the listed transformations only, each with its residuals when asked, and recommends nothing without the
/// leave-one-out; asked as before it answers as before. A list that can't be read is refused, here and as a fit made ahead starts.
#[test]
fn compare_answers_the_transformations_listed() {
    let mut s = world();
    let wobble = |i: usize| ((i * 37 % 11) as f64 - 5.0) * 0.4;
    let points: Vec<Value> = (0..12)
        .map(|i| {
            let (c, r) = (f64::from(i % 4) * 100.0, f64::from(i / 4) * 100.0);
            json!([c, r, 500_000.0 + 10.0 * c + 2.0 * r + wobble(i as usize), 4_000_000.0 - 10.0 * r + c + wobble(i as usize + 50)])
        })
        .collect();
    let ids =
        |a: &Value| a["transforms"].as_array().unwrap().iter().map(|t| t["transform"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let all = s.run("raster.gcpFit", &json!({"points": points, "compare": true})).unwrap();
    assert_eq!(ids(&all), ["similarity", "affine", "projective", "polynomial2", "polynomial3", "spline"], "as before without a list");
    assert!(all["transforms"][1]["residuals"].is_null(), "the errors only, as before");

    let some = s.run("raster.gcpFit", &json!({"points": points, "compare": true, "transforms": ["spline", "affine"]})).unwrap();
    assert_eq!(ids(&some), ["affine", "spline"], "only those listed, in the usual order");
    assert!(some["recommended"].is_string(), "{some}");

    let full = s.run("raster.gcpFit", &json!({"points": points, "compare": true, "transforms": ["affine"], "residuals": true})).unwrap();
    assert_eq!(full["transforms"][0]["residuals"].as_array().map(Vec::len), Some(12), "{full}");
    assert!(full["transforms"][0]["residuals"][0]["leaveOneOut"].is_object(), "each point's left-out error comes with it");

    let quick = s.run("raster.gcpFit", &json!({"points": points, "compare": true, "leaveOneOut": false})).unwrap();
    assert!(quick["recommended"].is_null(), "nothing to recommend by without the leave-one-out: {quick}");
    assert!(quick["transforms"][1]["leaveOneOut"].is_null() && quick["transforms"][1]["rmse"]["pixels"].is_f64(), "{quick}");

    // One that is listed and short of points is a row with its reason, not a refusal.
    let few: Vec<Value> = [0, 1, 4].iter().map(|&i| points[i].clone()).collect();
    let short = s.run("raster.gcpFit", &json!({"points": few, "compare": true, "transforms": ["affine", "polynomial3"]})).unwrap();
    assert!(short["transforms"][0]["rmse"].is_object());
    assert!(short["transforms"][1]["error"].as_str().is_some_and(|e| e.contains("at least 10")), "{short}");

    // Every one listed short of points: the refusal gives each one's reason, not "on top of each other".
    let only_short = s.run("raster.gcpFit", &json!({"points": few, "compare": true, "transforms": ["polynomial3"]})).unwrap_err();
    assert!(only_short.contains("polynomial3") && only_short.contains("at least 10"), "{only_short}");

    for wrong in [json!([]), json!(["magic"]), json!("affine"), json!([3]), json!(["affine", null])] {
        let asked = json!({"points": points, "compare": true, "transforms": wrong});
        let here = s.run("raster.gcpFit", &asked).unwrap_err();
        assert!(here.contains("transforms"), "{wrong}: {here}");
        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(crate::cmd::reads::read_ahead(&mut s, "raster.gcpFit", &asked).err(), Some(here), "{wrong}: refused as it starts");
    }
}

/// #6503: `transforms` and `residuals` belong to the comparison: on a single fit they are refused, not dropped without a word.
#[test]
fn a_single_fit_refuses_the_comparisons_parameters() {
    let mut s = world();
    let points = json!([[0, 0, 500000.0, 4000000.0], [100, 0, 501000.0, 4000000.0], [0, 100, 500000.0, 3999000.0]]);
    let mut one = |extra: Value| {
        let mut p = json!({"points": points});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        s.run("raster.gcpFit", &p)
    };
    assert!(one(json!({"transforms": ["affine"]})).unwrap_err().contains("goes with compare: true"));
    assert!(one(json!({"residuals": true})).unwrap_err().contains("goes with compare: true"));
    assert!(one(json!({"transforms": null, "residuals": null})).is_ok(), "null is no value");
    assert!(one(json!({"residuals": false})).is_ok(), "false asks for none");
    assert!(one(json!({"compare": true, "transforms": ["affine"]})).is_ok());
}
