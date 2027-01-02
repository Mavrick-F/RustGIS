//! File Geodatabase text annotation as point labels at the saved ink footprints.
use crate::Session;
use rustgis_map::qgis::{ProjectLayer, Report};

#[cfg(not(target_arch = "wasm32"))]
use {
    rustgis_data::{
        Dataset, Field, FieldType, Geometry, GeometryType, Value, ValueRef,
        loss::{LossCode, LossKind, Note},
    },
    rustgis_map::{LabelPlacement, Labeling, Renderer, Rgba, Symbol, qgis::NoteKind},
    std::{borrow::Cow, collections::BTreeSet, path::Path},
};

#[cfg(target_arch = "wasm32")]
pub(in crate::cmd) fn add(_: &mut Session, _: &ProjectLayer, _: &mut Report) -> Result<String, String> {
    Err("File Geodatabase annotation is available on desktop".into())
}

#[cfg(not(target_arch = "wasm32"))]
pub(in crate::cmd) fn add(s: &mut Session, layer: &ProjectLayer, report: &mut Report) -> Result<String, String> {
    let rustgis_map::qgis::Source::File { path, layer: Some(table), .. } = &layer.source else {
        return Err("Annotation requires a named File Geodatabase feature class".into());
    };
    let path = Path::new(path);
    rustgis_data::open_guard::check(path).map_err(|_| "The annotation source cannot be opened as a local file")?;
    let read = rustgis_data::filegdb::read_dir(path, Some(table)).map_err(|error| {
        if matches!(error, rustgis_data::DataError::Cancelled) {
            error.to_string()
        } else {
            "Could not read the File Geodatabase annotation feature class".into()
        }
    })?;
    let [(source, read_report)] = read.layers.as_slice() else {
        return Err("Could not read the File Geodatabase annotation feature class".into());
    };
    for note in read.notes.into_iter().chain(read_report.messages.iter().cloned()) {
        record_source_loss(report, &layer.name, &note);
        s.say(note);
    }
    let dataset = points(source, &layer.name, &layer.style.hidden_annotation_classes, report)?;
    let id = super::super::layer::add_dataset(s, dataset);
    let added = s.map_mut().layer_mut(id).ok_or("Annotation layer could not be added")?;
    added.visible = layer.visible;
    layer.style.apply(added);
    let invisible = Rgba::new(0, 0, 0, 0);
    let symbol = Symbol { fill: invisible, stroke: invisible, size: 0., stroke_width: 0., ..Symbol::default_for(GeometryType::Point, id) };
    added.renderer = Renderer::Single(symbol);
    let mut labels = Labeling::default_for(&added.dataset);
    labels.enabled = true;
    labels.default.field = "text".into();
    labels.default.placement = LabelPlacement::Center;
    labels.default.show_all = true;
    labels.default.halo = false;
    labels.default.by.angle = Some("angle".into());
    labels.default.by.size = Some("points".into());
    added.labels = labels;
    Ok(added.name.clone())
}

#[cfg(not(target_arch = "wasm32"))]
fn record_source_loss(report: &mut Report, layer: &str, note: &Note) {
    if let Some(code) = note.loss {
        // The import report has two dispositions: data left out, and data kept with a change.
        let kind = match code.spec().kind {
            LossKind::Dropped => NoteKind::Skipped,
            LossKind::Approximated | LossKind::Changed | LossKind::Assumed => NoteKind::Approximated,
        };
        let count = note.tally.as_ref().and_then(|t| t.count).and_then(|n| usize::try_from(n).ok()).unwrap_or(1);
        report.lost_notified_count(layer, kind, code, note.text.as_str(), count);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn points(source: &Dataset, name: &str, hidden: &BTreeSet<u32>, report: &mut Report) -> Result<Dataset, String> {
    let text = source.field_index("TextString").ok_or("Annotation has no readable text field")?;
    let status = source.field_index("Status").ok_or("Annotation has no placement status field")?;
    let class = if hidden.is_empty() {
        None
    } else {
        Some(source.field_index("AnnotationClassID").ok_or("Annotation has hidden classes but no readable annotation class field")?)
    };
    let angle = source.field_index("Angle");
    let font_size = source.field_index("FontSize");
    let fields = vec![Field::new("text", FieldType::Text), Field::new("angle", FieldType::Double), Field::new("points", FieldType::Double)];
    let mut dataset = Dataset::new(name, GeometryType::Point, fields);
    // The source reader bounds its own table. While we hold it, also bound the compact result
    // (text and one point per placed row), including spare capacity and row bookkeeping.
    let mut room = rustgis_data::memory::planned(256 << 20, usize::MAX, 1);
    dataset.hold_as(source.coord_crs(), source.crs)?;
    let mut skipped = 0;
    let mut hidden_or_unknown = 0;
    for (index, row) in source.features.rows().enumerate() {
        rustgis_data::progress::check().map_err(|e| e.to_string())?;
        // Only placed annotations are eligible for this text layer.
        if source.value(index, status).as_f64() != Some(0.) {
            skipped += 1;
            continue;
        }
        if let Some(field) = class {
            let class_id = source.value(index, field).as_f64().filter(|n| n.fract() == 0. && (0. ..=f64::from(u32::MAX)).contains(n));
            if class_id.is_none_or(|id| hidden.contains(&(id as u32))) {
                hidden_or_unknown += 1;
                continue;
            }
        }
        let ValueRef::Text(label) = source.value(index, text) else {
            skipped += 1;
            continue;
        };
        let bounds = row.extent();
        if bounds.is_empty() {
            skipped += 1;
            continue;
        }
        let label = plain_text(label);
        if label.trim().is_empty() {
            skipped += 1;
            continue;
        }
        room = room
            .checked_sub(256usize.saturating_add(label.len().saturating_mul(2)))
            .ok_or("Annotation is too large to copy. Import a smaller feature class.")?;
        // File Geodatabase angles run counterclockwise from east, as checked against the
        // straight footprints in Ex13. RustGIS label expressions use clockwise degrees.
        let angle = angle.and_then(|field| source.value(index, field).as_f64()).filter(|v| v.is_finite()).map(|v| -v);
        let points = font_size.and_then(|field| source.value(index, field).as_f64()).filter(|v| v.is_finite() && *v > 0.);
        dataset.push_next(
            Some(Geometry::Point(bounds.center())),
            vec![Value::Text(label.into_owned()), angle.map_or(Value::Null, Value::Float), points.map_or(Value::Null, Value::Float)],
        );
    }
    report.lost_count(
        name,
        NoteKind::Skipped,
        LossCode::DroppedArcgisAnnotation,
        "annotation without placed text or a usable footprint",
        skipped,
    );
    report.lost_count(
        name,
        NoteKind::Skipped,
        LossCode::DroppedArcgisAnnotation,
        "annotation in a hidden class or without a readable class ID",
        hidden_or_unknown,
    );
    if dataset.features.is_empty() {
        return Err("No placed annotation with readable text and a usable footprint".into());
    }
    // Shape is the outline, not the text baseline. The binary Element (symbol and text
    // geometry), reference-scale behaviour and unplaced text remain in the source.
    report.lost_count(
        name,
        NoteKind::Approximated,
        LossCode::ApproximatedArcgisAnnotation,
        "annotation uses footprint centres and fallback text styling",
        dataset.features.len(),
    );
    Ok(dataset)
}

// ArcGIS Pro text formatting tags are distinct from plain text. Keep unknown
// markup literal and remove only the formatting that the fallback cannot draw.
#[cfg(not(target_arch = "wasm32"))]
fn plain_text(text: &str) -> Cow<'_, str> {
    if !text.contains('<') {
        return Cow::Borrowed(text);
    }
    let mut segments = text.split('<');
    let mut output = String::from(segments.next().unwrap_or_default());
    let mut changed = false;
    let mut literal = false;
    for segment in segments {
        if let Some((tag, after)) = segment.split_once('>') {
            let name = tag.trim_start_matches('/').split(|c: char| c.is_ascii_whitespace() || c == '/').next().unwrap_or_default();
            if name.eq_ignore_ascii_case("notag") {
                literal = !tag.starts_with('/');
                output.push_str(after);
                changed = true;
                continue;
            }
            if !literal
                && name.len() <= 5
                && matches!(
                    name.to_ascii_uppercase().as_str(),
                    "ACP"
                        | "ALIGN"
                        | "BOL"
                        | "_BOL"
                        | "CLR"
                        | "CHR"
                        | "FNT"
                        | "ITA"
                        | "_ITA"
                        | "LIN"
                        | "SCP"
                        | "STK"
                        | "SUB"
                        | "SUP"
                        | "UND"
                        | "_UND"
                        | "WRD"
                )
            {
                output.push_str(after);
                changed = true;
                continue;
            }
        }
        output.push('<');
        output.push_str(segment);
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    Cow::Owned(output.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rustgis_geom::Coord;

    #[test]
    fn arcgis_annotation_keeps_source_approximations_distinct_from_omissions() {
        let mut report = Report::default();
        record_source_loss(&mut report, "Towns", &Note::loss(LossCode::ApproximatedCurve, "curves drawn straight"));
        record_source_loss(&mut report, "Towns", &Note::loss(LossCode::DroppedFeature, "unreadable record"));
        assert_eq!(report.notes[0].kind, NoteKind::Approximated);
        assert_eq!(report.notes[1].kind, NoteKind::Skipped);
        assert_eq!(report.unnotified_count(0), 0);
        assert_eq!(report.unnotified_count(1), 0);
    }

    #[test]
    fn arcgis_annotation_strips_formatting_but_keeps_literal_text() {
        assert_eq!(plain_text("<BOL>Main &amp; <ITA>First</ITA> &lt; 2</BOL>"), "Main & First < 2");
        assert_eq!(plain_text("a < b &amp; <unknown>"), "a < b &amp; <unknown>");
        assert_eq!(plain_text("<notag><BOL>Literal</notag>"), "<BOL>Literal");
    }

    #[test]
    fn arcgis_annotation_resolves_named_file_geodatabase_source() {
        let text = serde_json::json!({
            "type": "CIMLayerDocument",
            "layers": ["CIMPATH=map/anno.json"],
            "layerDefinitions": [{
                "type": "CIMAnnotationLayer",
                "name": "Street names",
                "uRI": "CIMPATH=map/anno.json",
                "minScale": 12_000,
                "refreshRate": -1,
                "barrierWeight": "High",
                "drawUnplacedAnnotation": false,
                "symbolSubstitutionType": "None",
                "drawGeometry": false,
                "drawGeometryPointSymbol": {"type":"CIMSymbolReference"},
                "subLayers": [{"type":"CIMAnnotationSubLayer","subLayerID":"2","expanded":true,"showLegends":true,"serviceLayerID":0},
                              {"type":"CIMAnnotationSubLayer","subLayerID":3,"visibility":true,"maxScale":800},
                              {"type":"CIMAnnotationSubLayer","subLayerID":4,"visibility":false}],
                "featureTable": {
                    "dataConnection": {
                        "type": "CIMFeatureDatasetDataConnection",
                        "workspaceConnectionString": "DATABASE=source.gdb",
                        "workspaceFactory": "FileGDB",
                        "featureDataset": "Town",
                        "dataset": "Base_Anno"
                    }
                }
            }]
        })
        .to_string();
        let parsed = super::super::parse(&serde_json::json!({"text": text, "dir": "/example"})).unwrap();
        let [layer] = parsed.project.layers.as_slice() else {
            panic!("expected one annotation layer");
        };
        assert_eq!(layer.kind, "arcgis-annotation");
        assert!(!layer.visible);
        assert!(!layer.checked);
        assert_eq!(layer.style.min_scale, Some(Some(12_000.)));
        assert_eq!(layer.style.hidden_annotation_classes, BTreeSet::from([2, 4]));
        assert!(parsed.report.notes.iter().any(|n| n.text == "annotation class scale limit" && n.count == 1));
        assert!(matches!(&layer.source, rustgis_map::qgis::Source::File { path, layer: Some(table), .. }
            if Path::new(path) == Path::new("/example").join("source.gdb") && table == "Base_Anno"));
        assert_eq!(parsed.report.notes.len(), 1, "{:?}", parsed.report.notes);
    }

    #[test]
    fn arcgis_annotation_keeps_placed_text_and_counts_approximation_and_omissions() {
        let fields = [
            ("TextString", FieldType::Text),
            ("Status", FieldType::Integer),
            ("Angle", FieldType::Double),
            ("FontSize", FieldType::Double),
            ("AnnotationClassID", FieldType::Integer),
        ]
        .into_iter()
        .map(|(name, ty)| Field::new(name, ty))
        .collect();
        let mut source = Dataset::new("Street names", GeometryType::Polygon, fields);
        let footprint = Geometry::Polygon(vec![vec![vec![
            Coord::new(0., 0.),
            Coord::new(2., 0.),
            Coord::new(2., 4.),
            Coord::new(0., 4.),
            Coord::new(0., 0.),
        ]]]);
        source.push_next(
            Some(footprint.clone()),
            vec![Value::Text("Main Street".into()), Value::Int(0), Value::Float(22.), Value::Float(8.), Value::Int(0)],
        );
        source.push_next(
            Some(footprint.clone()),
            vec![Value::Text("Second Street".into()), Value::Int(0), Value::Float(-30.), Value::Float(100.), Value::Int(3)],
        );
        for (label, status, class) in [("Unplaced", 1, 0), ("Hidden", 0, 2)] {
            source.push_next(
                Some(footprint.clone()),
                vec![Value::Text(label.into()), Value::Int(status), Value::Float(0.), Value::Float(8.), Value::Int(class)],
            );
        }

        let mut report = Report::default();
        let imported = points(&source, "Street names", &BTreeSet::from([2]), &mut report).unwrap();
        assert_eq!(imported.features.len(), 2);
        assert_eq!(imported.features.row(0).unwrap().geometry().as_deref(), Some(&Geometry::Point(Coord::new(1., 2.))));
        assert_eq!(imported.value(0, 0), Value::Text("Main Street".into()));
        assert_eq!(imported.value(0, 1), Value::Float(-22.));
        assert_eq!(imported.value(0, 2), Value::Float(8.));
        assert_eq!(imported.value(1, 2), Value::Float(100.));
        assert!(
            report
                .notes
                .iter()
                .any(|n| n.layer == "Street names" && n.count == 2 && n.loss == Some(LossCode::ApproximatedArcgisAnnotation))
        );
        assert!(
            report
                .notes
                .iter()
                .filter(|n| n.layer == "Street names" && n.count == 1 && n.loss == Some(LossCode::DroppedArcgisAnnotation))
                .count()
                == 2
        );
    }
}
