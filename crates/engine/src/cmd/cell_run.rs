//! Single-output raster calculations over a whole read or the existing block reader and writer.

use super::workflows::{self, Input, Made, Read, Then};
use crate::Session;
use rustgis_data::raster::Raster;
use rustgis_geom::Extent;
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use super::in_blocks::{self, BlockPlan, Blocks, Shape};

/// The input storage keeps ownership and memory accounting as long as the kernel uses its cells.
pub(super) trait CellSource {
    type Window;
    type Cells;

    fn read_cells(&self, window: Self::Window) -> Result<Self::Cells, String>;

    fn calculate<P>(
        &self,
        window: Self::Window,
        kernel: impl FnOnce(&Self::Cells) -> Result<P, String>,
    ) -> Result<(Self::Cells, P), String> {
        let cells = self.read_cells(window)?;
        let output = kernel(&cells)?;
        Ok((cells, output))
    }
}

impl CellSource for Input {
    type Window = ();
    type Cells = Read;

    fn read_cells(&self, (): ()) -> Result<Read, String> {
        self.read()
    }
}

pub(crate) type Access = fn(&Input, &Value) -> Option<u32>;

pub(super) const POINTWISE: Access = |_, _| Some(0);

/// The function declares how many neighbouring cells it reads. Quoted bands of another layer
/// still require alignment on a whole grid.
pub(super) fn function_access(input: &Input, params: &Value) -> Option<u32> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (input, params);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let function = params.get("function").and_then(Value::as_str)?;
        let halo = in_blocks::function_halo(function)?;
        if function == "bandMath"
            && params
                .get("expression")
                .and_then(Value::as_str)
                .and_then(|expr| rustgis_analysis::rasterops::band_math_refs(expr).ok())
                .is_some_and(|refs| refs.iter().any(|r| !r.layer.eq_ignore_ascii_case(input.layer_name())))
        {
            return None;
        }
        Some(halo)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn plan(input: &Input, params: &Value, access: Access) -> Option<BlockPlan> {
    let plan = BlockPlan::for_input(input)?;
    Some(plan.with_halo(access(input, params)?))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn writes_file(s: &super::InputContext<'_>, params: &Value, access: Access) -> bool {
    // Policy's named layer parameters use the same input and plan as execution.
    let Some(name) = params.get("layer").and_then(Value::as_str) else { return false };
    let Ok(input) = Input::of(s, name) else { return false };
    plan(&input, params, access).is_some_and(|plan| plan.writes_file())
}

pub(super) enum Job {
    Whole(Input),
    #[cfg(not(target_arch = "wasm32"))]
    Blocks(Blocks),
}

/// A block's full input extent and the rectangle to keep in this read's local coordinates.
pub(super) type Window<'a> = (&'a Extent, [usize; 4]);

pub(super) enum Output {
    Whole(Box<Read>, Vec<f32>),
    #[cfg(not(target_arch = "wasm32"))]
    Blocks(Box<Made>),
}

impl Job {
    pub(super) fn plan(s: &Session, input: Input, out: &str, params: &Value, access: Access) -> Result<Self, String> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(plan) = plan(&input, params, access)
            && let Some(blocks) = plan.prepare(s, &input, out)?
        {
            return Ok(Self::Blocks(blocks));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (s, out, params, access);
        Ok(Self::Whole(input))
    }

    /// Runs one kernel per read. The block writer owns trimming the halo and landing the output.
    pub(super) fn run(
        self,
        mut kernel: impl FnMut(&Raster, Option<Window<'_>>) -> Result<Vec<f32>, String>,
        #[cfg(not(target_arch = "wasm32"))] shape: impl FnOnce() -> Shape,
    ) -> Result<Output, String> {
        match self {
            Self::Whole(input) => {
                let (read, cells) = input.calculate((), |r| kernel(r, None))?;
                Ok(Output::Whole(Box::new(read), cells))
            }
            #[cfg(not(target_arch = "wasm32"))]
            Self::Blocks(blocks) => {
                blocks.run_window(|r, ground, core| kernel(r, Some((ground, core))), shape()).map(|made| Output::Blocks(Box::new(made)))
            }
        }
    }
}

impl Output {
    pub(super) fn finish(self, derive: impl FnOnce(&Raster, Vec<f32>) -> Result<Raster, String>, notes: Then) -> Result<Made, String> {
        match self {
            Self::Whole(read, cells) => workflows::made_then(derive(&read, cells)?, None, Some(notes)),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Blocks(made) => Ok(workflows::also(*made, notes)),
        }
    }
}
