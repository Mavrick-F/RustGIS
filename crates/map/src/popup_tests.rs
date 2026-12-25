use super::*;
use crate::design::{Subtype, Subtypes};
use rustgis_data::{Field, FieldType, GeometryType, Value};

fn map(popup: Popup) -> Map {
    let mut name = Field::new("NAME", FieldType::Text);
    name.alias = Some("Name".into());
    let fields = vec![name, Field::new("KIND", FieldType::Integer), Field::new("AREA", FieldType::Double)];
    let mut ds = Dataset::new("Lakes", GeometryType::None, fields);
    ds.push(None, vec![Value::Text("Long Lake".into()), Value::Int(2), Value::Float(1234.5)]);
    ds.push(None, vec![Value::Text("Mud Pond".into()), Value::Int(1), Value::Null]);
    let mut map = Map::new("m");
    let id = map.add_dataset(ds);
    let l = map.layer_mut(id).unwrap();
    let kinds = vec![(Value::Int(1), "Pond".to_string()), (Value::Int(2), "Lake".to_string())];
    l.design.domains.push(crate::design::Domain { field: "KIND".into(), kind: DomainKind::Coded(kinds) });
    l.popup = Some(popup);
    map
}

fn shown(popup: Popup, row: usize) -> Shown {
    let map = map(popup);
    show(&map, &map.layers[0], row, 1000.0).unwrap()
}

fn row(field: &str, format: &str) -> FieldRow {
    FieldRow { field: field.into(), format: format.into(), ..FieldRow::default() }
}

fn text(t: &str) -> Part {
    Part::Text(vec![Run { text: t.into(), ..Run::default() }])
}

#[test]
fn titles_tables_and_texts_are_filled_in() {
    let popup = Popup {
        title: "{name} ({expression/size})".into(),
        scripts: vec![Script { name: "size".into(), title: "Size".into(), arcade: "Round($feature.AREA / 100) + ' ha'".into() }],
        parts: vec![
            text("A {KIND} {of {braces}"),
            Part::Fields { title: String::new(), rows: vec![row("NAME", ""), row("AREA", "#,##0.00"), row("expression/size", "")] },
            Part::Image { title: "{NAME}".into(), url: "https://example.org/{KIND}.png".into(), link: String::new() },
        ],
        ..Popup::default()
    };
    let s = shown(popup.clone(), 0);
    assert_eq!(s.title, "Long Lake (12 ha)");
    let rows = [("Name", "Long Lake"), ("AREA", "1,234.50"), ("Size", "12 ha")].map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(s.parts[1], ShownPart::Fields { title: String::new(), rows: rows.to_vec() });
    assert_eq!(s.parts[2], ShownPart::Image { title: "Long Lake".into(), url: "https://example.org/Lake.png".into(), link: String::new() });
    // `{of {braces}` opens a brace that nothing closes, and names a field there isn't.
    assert_eq!(s.parts[0], ShownPart::Text(vec![Run { text: "A Lake {of ".into(), ..Run::default() }]));
    assert_eq!(s.problems, ["no field named braces"]);
    let json = serde_json::to_string(&popup).unwrap();
    assert_eq!(serde_json::from_str::<Popup>(&json).unwrap(), popup);
}

#[test]
fn a_table_with_no_rows_of_its_own_lists_every_field() {
    let s = shown(Popup { parts: vec![Part::Fields { title: String::new(), rows: vec![] }], ..Popup::default() }, 1);
    let rows = [("Name", "Mud Pond"), ("KIND", "Pond"), ("AREA", "<Null>")].map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(s.parts, [ShownPart::Fields { title: String::new(), rows: rows.to_vec() }]);
    assert!(s.problems.is_empty());
}

#[test]
fn scripts_give_texts_and_tables_and_read_other_layers() {
    let part = |script: &str| Part::Arcade { title: "Part".into(), script: script.into() };
    let popup = Popup {
        parts: vec![
            part("var n = Count(FeatureSetByName($map, 'Lakes')); return {type: 'text', text: '<b>' + n + '</b> lakes'}"),
            part(
                "return {type: 'fields', title: 'T', fieldInfos: [{fieldName: 'a', label: 'A'}, {fieldName: 'b', visible: false}], attributes: {a: 1, b: 2}}",
            ),
            part("return {type: 'media'}"),
            part("return $feature.NOPE"),
            part("return null"),
        ],
        ..Popup::default()
    };
    let s = shown(popup, 0);
    let bold = Run { text: "2".into(), bold: true, link: String::new() };
    assert_eq!(s.parts[0], ShownPart::Text(vec![bold, Run { text: " lakes".into(), ..Run::default() }]));
    assert_eq!(s.parts[1], ShownPart::Fields { title: "T".into(), rows: vec![("A".into(), "1".into())] });
    assert_eq!(s.parts.len(), 2);
    assert_eq!(s.problems.len(), 2, "{:?}", s.problems);
}

#[test]
fn a_subtype_is_shown_by_its_name() {
    let mut map = map(Popup { title: "{AREA}".into(), ..Popup::default() });
    let small = Subtype { code: 1234, name: "Small".into(), defaults: vec![] };
    map.layers[0].design.subtypes = Some(Subtypes { field: "AREA".into(), subtypes: vec![small] });
    assert_eq!(show(&map, &map.layers[0], 0, 1.0).unwrap().title, "1234.5");
    map.layers[0].dataset.features = Default::default();
    assert_eq!(show(&map, &map.layers[0], 0, 1.0), None);
}

#[test]
fn html_becomes_lines_with_bold_and_links() {
    let (parts, styled) = html(
        "<div><p style=\"font-weight:bold\">A &lt; B&nbsp;</p><p>see <a href='https://example.org/?a=1&amp;b={ID}'>this\n page</a>.<br/>Then</p></div><style>p {x}</style>",
    );
    let run = |t: &str| Run { text: t.into(), ..Run::default() };
    assert_eq!(
        parts,
        [Part::Text(vec![
            Run { bold: true, ..run("A < B\u{a0}") },
            run("\nsee "),
            Run { link: "https://example.org/?a=1&b={ID}".into(), ..run("this page") },
            run(".\nThen"),
        ])]
    );
    assert!(!styled);
    assert!(html("<span style='color: red'>x</span>").1);
    assert_eq!(html("<p><span></span></p>"), (vec![], false));
    assert_eq!(html("a < b"), (vec![text("a < b")], false));
    let (parts, _) = html("one<img src=\"{pic}\" alt='P'>two");
    assert_eq!(parts, [text("one"), Part::Image { title: "P".into(), url: "{pic}".into(), link: String::new() }, text("two")]);
}

#[test]
fn awkward_texts_are_read_without_harm() {
    for t in ["<", "&", "<a href=>", "<a href", "&#x110000;", "&#;", "{", "{}", "{ }", "</b></b>", "<p", "é&é;<é>", "<td></td><img src='"]
    {
        let _ = html(t);
        let _ = names(t);
        shown(Popup { title: t.into(), parts: vec![text(t)], ..Popup::default() }, 0);
    }
    assert!(html(&"<b>".repeat(10_000)).0.is_empty());
}

#[test]
fn a_popup_is_filled_in_on_another_thread_until_it_is_cancelled() {
    use std::sync::atomic::AtomicBool;
    let script = |arcade: &str| Script { name: "n".into(), title: String::new(), arcade: arcade.into() };
    let popup = |arcade: &str| Popup { title: "{expression/n}".into(), scripts: vec![script(arcade)], ..Popup::default() };
    let asked = |p: Popup| {
        let map = map(p);
        Question::new(&map, &map.layers[0], 0, 1000.0).unwrap()
    };
    assert!(!asked(Popup { title: "{NAME}".into(), ..Popup::default() }).runs_scripts());
    let all = asked(popup("Count($Layer) + Count(FeatureSetByName($map, 'Lakes'))"));
    assert!(all.runs_scripts());
    assert_eq!(std::thread::Builder::new().spawn(move || all.answer().unwrap().title).unwrap().join().unwrap(), "4");
    let long = asked(popup("var n = 0; while (true) { n++ } n"));
    assert_eq!(long.answer().unwrap().problems.len(), 1, "it ends at its limit, and says so");
    let _stop = rustgis_data::progress::also_stop_when(Arc::new(AtomicBool::new(true)));
    assert!(matches!(long.answer(), Err(rustgis_data::DataError::Cancelled)));
}
