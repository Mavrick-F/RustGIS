//! Made-up features for layers whose data is not at hand: a layer file holds how a layer is
//! drawn, not its data. Each class of a layer's renderer gets features, so every symbol shows, and
//! all layers share one made-up town, so they overlap in their drawing order as on a map.

use rustgis_data::{Dataset, Field, FieldType, Geometry, GeometryType, Value};
use rustgis_geom::Coord;
use rustgis_map::symbology::Renderer;

/// The town: blocks across and down, and a block's side in degrees.
const ACROSS: usize = 8;
const DOWN: usize = 6;
const SIDE: f64 = 0.01;

/// A number from 0 to 1 that `a`, `b` and `salt` always give.
fn jitter(a: usize, b: usize, salt: usize) -> f64 {
    let x = ((a * 127 + b * 311 + salt * 74) as f64).sin() * 43_758.545;
    x - x.floor()
}

/// The corner of the town's blocks at column `i` and row `j`.
fn corner(i: usize, j: usize) -> Coord {
    let at = |n: usize, salt| (n as f64 + 0.35 * jitter(i, j, salt)) * SIDE;
    Coord { x: at(i, 1), y: at(j, 2) }
}

/// The class of the renderer each feature takes in turn: the value of its field.
fn values(renderer: &Renderer) -> Vec<Value> {
    match renderer {
        Renderer::Unique { classes, .. } => {
            classes.iter().map(|(v, _)| v.parse::<f64>().map_or_else(|_| Value::Text(v.as_str().into()), Value::Float)).collect()
        }
        Renderer::Graduated { breaks, min, .. } => {
            let mut low = if *min > f64::MIN / 2.0 { *min } else { breaks.first().copied().unwrap_or(0.0) - 1.0 };
            let mut out = Vec::new();
            for b in breaks {
                out.push(Value::Float(if *b < f64::MAX / 2.0 { f64::midpoint(low, *b) } else { low + 1.0 }));
                low = *b;
            }
            out
        }
        Renderer::Proportional { min, max, .. } => (0..5).map(|i| Value::Float(min + (max - min) * f64::from(i) / 4.0)).collect(),
        Renderer::Single(_) => Vec::new(),
    }
}

/// The field a renderer classes features by; one classed by an expression is turned to a field.
fn class_field(renderer: &mut Renderer) -> Option<String> {
    match renderer {
        Renderer::Unique { field, expression, .. } => {
            if expression.take().is_some() || field.is_empty() {
                *field = "class".into();
            }
            Some(field.clone())
        }
        Renderer::Graduated { field, .. } | Renderer::Proportional { field, .. } => Some(field.clone()),
        Renderer::Single(_) => None,
    }
}

fn shapes(geometry: GeometryType) -> Vec<Geometry> {
    let mut out = Vec::new();
    match geometry {
        GeometryType::Point => {
            for j in 0..DOWN {
                for i in 0..ACROSS {
                    let c = corner(i, j);
                    out.push(Geometry::Point(Coord {
                        x: c.x + SIDE * (0.3 + 0.4 * jitter(i, j, 3)),
                        y: c.y + SIDE * (0.3 + 0.4 * jitter(i, j, 4)),
                    }));
                }
            }
        }
        GeometryType::Polyline => {
            for j in 0..=DOWN {
                out.push(Geometry::Line(vec![(0..=ACROSS).map(|i| corner(i, j)).collect()]));
            }
            for i in 0..=ACROSS {
                out.push(Geometry::Line(vec![(0..=DOWN).map(|j| corner(i, j)).collect()]));
            }
        }
        _ => {
            for j in 0..DOWN {
                for i in 0..ACROSS {
                    let ring = [(0, 0), (0, 1), (1, 1), (1, 0), (0, 0)].map(|(a, b)| corner(i + a, j + b));
                    out.push(Geometry::Polygon(vec![vec![ring.to_vec()]]));
                }
            }
        }
    }
    out
}

/// Fills `ds`, a layer's empty dataset, with the town's features, classed for `renderer` in turn.
/// Every other field gets a short sample value, so labels have text to show.
pub fn fill(ds: &mut Dataset, renderer: &mut Renderer) {
    let field = class_field(renderer);
    let values = values(renderer);
    if let Some(field) = &field {
        let ty = if values.iter().any(|v| matches!(v, Value::Text(_))) { FieldType::Text } else { FieldType::Double };
        if !ds.fields.iter().any(|f| f.name.eq_ignore_ascii_case(field)) {
            ds.fields.push(Field::new(field.clone(), ty));
        }
    }
    let names = ["Oak", "Mill", "Station", "River", "Market", "Church", "Hill", "Park"];
    for (n, shape) in shapes(ds.geometry_type).into_iter().enumerate() {
        let attrs = ds
            .fields
            .iter()
            .map(|f| match &field {
                Some(name) if f.name.eq_ignore_ascii_case(name) => values.get(n % values.len().max(1)).cloned().unwrap_or(Value::Null),
                _ => match f.ty {
                    FieldType::Text => Value::Text(names.get(n % names.len()).copied().unwrap_or_default().into()),
                    FieldType::Integer => Value::Int(n as i64 + 1),
                    FieldType::Double => Value::Float(n as f64 + 1.0),
                    _ => Value::Null,
                },
            })
            .collect();
        ds.push(Some(shape), attrs);
    }
}
