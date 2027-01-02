use super::{ChainStepInput, ChainStepPlan, ErrorCode, Raster, Remaps, b, ps, rasterops, remap_ranges};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

pub(super) fn eligible(step: &ChainStepPlan) -> bool {
    matches!(step.func.as_str(), "bandMath" | "ndvi" | "remap" | "threshold")
        && step.bm_plan.as_ref().is_none_or(|plan| plan.extras.is_empty() && plan.step_extras.is_empty())
}

/// Only discard a step's raster if the next pixelwise step is its sole reader.
pub(super) fn runs(steps: &[ChainStepPlan]) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        if let Some(prev) = i.checked_sub(1)
            && eligible(step)
            && matches!(step.input, ChainStepInput::Step(from) if from == prev)
            && steps.get(prev).is_some_and(|st| st.last_use == Some(i) && eligible(st))
            && let Some(run) = runs.last_mut()
        {
            run.end += 1;
        } else {
            runs.push(i..i + 1);
        }
    }
    runs
}

enum PixelOp {
    Math(rasterops::BandMathProgram),
    Remap { band: usize, ranges: Vec<(f64, f64, f64)>, keep: bool },
}

impl PixelOp {
    fn prepare(step: &ChainStepPlan, r: &Raster, bands: usize) -> Result<Self, String> {
        let p = &step.step;
        let band = super::super::raster::band_in(p, "band", bands).map_err(|e| format!("{}: {e}", r.name))?.unwrap_or(0);
        let compile = |expr: &str| {
            let aliases = step.bm_plan.as_ref().map_or(&[][..], |plan| plan.primary_bands.as_slice());
            rasterops::BandMathProgram::on_primary(expr, &r.name, bands, aliases).map(Self::Math)
        };
        match step.func.as_str() {
            "ndvi" => {
                let nir = super::super::raster::band_number(p, "nir", 4)?;
                let red = super::super::raster::band_number(p, "red", 3)?;
                compile(&format!("(b{nir} - b{red}) / (b{nir} + b{red})"))
            }
            "bandMath" => compile(ps(p, "expression").ok_or("expression is required (b1, b2… with + - * /)")?),
            _ => Ok(Self::Remap { band, ranges: remap_ranges(p)?, keep: b(p, "keep").unwrap_or(false) }),
        }
    }

    fn eval(&self, stack: &mut Vec<f64>, load: impl Fn(usize) -> f64) -> f64 {
        match self {
            Self::Math(program) => program.eval(stack, load),
            Self::Remap { band, ranges, keep } => rasterops::remap_value(load(*band), ranges, *keep),
        }
    }
}

#[derive(Default)]
struct Counts {
    past: AtomicUsize,
    valued: AtomicBool,
}

/// Run consecutive pixelwise steps with one output band and one evaluation stack per worker.
/// Round between steps exactly as when each step wrote its own Float32 band. A tile's margin
/// supplies later terrain steps but only its core belongs in the pixelwise notices.
pub(super) fn pixel_run(
    r: &Raster,
    steps: &[ChainStepPlan],
    run: Range<usize>,
    core: Option<[usize; 4]>,
    notices: &mut Remaps,
) -> Result<Vec<f32>, String> {
    r.require_coordinates_coded()?;
    let ops: Vec<_> = run
        .clone()
        .zip(steps.get(run.clone()).ok_or("missing pixel steps")?)
        .map(|(i, step)| {
            let bands = if i == run.start { r.band_count() } else { 1 };
            PixelOp::prepare(step, r, bands).map_err(|e| ErrorCode::with_context(&e, format!("step {} ({})", i + 1, step.func)))
        })
        .collect::<Result<_, _>>()?;
    let counts: Vec<_> = ops.iter().map(|_| Counts::default()).collect();
    let width = r.width as usize;
    let n = width * r.height as usize;
    let Some((first, rest)) = ops.split_first() else { return Err("the chain made no raster".into()) };
    let Some((first_counts, rest_counts)) = counts.split_first() else { return Err("missing pixel step counts".into()) };
    let cells = rasterops::per_index(n, width, ops.len(), Vec::new, |stack, i| {
        let kept = || core.is_none_or(|[x0, y0, x1, y1]| (x0..x1).contains(&(i % width)) && (y0..y1).contains(&(i / width)));
        let store = |value: f64, op: &PixelOp, count: &Counts| {
            if !value.is_finite() {
                return rasterops::NODATA;
            }
            let cell = value as f32;
            if !cell.is_finite() {
                if kept() {
                    count.past.fetch_add(1, Relaxed);
                }
                return rasterops::NODATA;
            }
            if matches!(op, PixelOp::Remap { .. }) && cell != rasterops::NODATA && !count.valued.load(Relaxed) && kept() {
                count.valued.store(true, Relaxed);
            }
            cell
        };
        let load =
            |band: usize| r.bands.get(band).and_then(|b| b.data.get(i)).copied().filter(|&v| r.is_valid(v)).map_or(f64::NAN, f64::from);
        let mut cell = store(first.eval(stack, load), first, first_counts);
        for (op, count) in rest.iter().zip(rest_counts) {
            let input = if cell == rasterops::NODATA { f64::NAN } else { f64::from(cell) };
            cell = store(op.eval(stack, |_| input), op, count);
        }
        cell
    })?;
    for (op, count) in ops.into_iter().zip(counts) {
        notices.past_f32.push((r.name.clone(), count.past.into_inner(), false));
        if let PixelOp::Remap { ranges, .. } = op {
            notices.empty.extend(ranges.into_iter().filter(|(lo, hi, _)| lo >= hi).map(|(lo, hi, _)| (r.name.clone(), lo, hi)));
            notices.remap_values.push((r.name.clone(), count.valued.into_inner()));
        }
    }
    Ok(cells)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustgis_data::raster::{ColorHint, Crs, GeoTransform};
    use serde_json::json;

    #[test]
    fn pixel_run_stores_float32_and_normalizes_nodata_between_steps() {
        let r = Raster::new(
            "source",
            3,
            1,
            vec![vec![1.0, 3.0, -9999.0]],
            GeoTransform { origin_x: 0.0, origin_y: 1.0, pixel_width: 1.0, pixel_height: -1.0 },
            Crs::WebMercator,
            Some(-9999.0),
            ColorHint::Gray,
            "Float32",
        )
        .unwrap();
        let step =
            |func: &str, step, input, last_use| ChainStepPlan { step, func: func.into(), input, target: None, bm_plan: None, last_use };
        let steps = [
            step("bandMath", json!({"expression": "b1 + 16777216"}), ChainStepInput::Layer(0), Some(1)),
            step("bandMath", json!({"expression": "con(isnull(b1), -1, b1 - 16777216)"}), ChainStepInput::Step(0), Some(2)),
            step("remap", json!({"ranges": [[0, 1, -3.4e38], [4, 5, 1e39], [1, 1, 9]], "keep": true}), ChainStepInput::Step(1), Some(3)),
            step("bandMath", json!({"expression": "con(isnull(b1), 9, b1)"}), ChainStepInput::Step(2), None),
        ];
        let runs = runs(&steps);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs.first(), Some(&(0..4)));
        let mut notices = Remaps::default();
        let out = pixel_run(&r, &steps, 0..4, None, &mut notices).unwrap();
        assert_eq!(out, [9.0, 9.0, -1.0]);
        assert_eq!(notices.past_f32.iter().map(|(_, count, _)| *count).sum::<usize>(), 1);
        assert_eq!(notices.empty, [("source".into(), 1.0, 1.0)]);
        assert_eq!(notices.remap_values, [("source".into(), true)]);
    }
}
