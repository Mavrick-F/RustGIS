//! Selections as files hold them, in region references and virtual datasets.

use super::bytes::Cursor;
use super::space::MAX_RANK;
use crate::{Error, Result, format_error};

/// The most elements of an irregular selection handled one by one.
const MAX_LISTED: u64 = 1 << 24;

/// A part of a dataset's elements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Region {
    None,
    All,
    /// Single elements, in the order they are listed.
    Points(Vec<Vec<u64>>),
    /// The same blocks at regular distances.
    Regular(Vec<Along>),
    /// Blocks from a first to a last element, both included.
    Blocks(Vec<(Vec<u64>, Vec<u64>)>),
}

/// A regular selection along one dimension: `count` blocks of `block` elements, `stride` apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Along {
    pub start: u64,
    pub stride: u64,
    /// None for blocks without end.
    pub count: Option<u64>,
    /// None for one block without end.
    pub block: Option<u64>,
}

impl Region {
    /// Reads an encoded selection.
    pub(crate) fn parse(c: &mut Cursor<'_>) -> Result<Self> {
        let kind = c.u32()?;
        let version = c.u32()?;
        let unknown = || Err(Error::Unsupported(format!("a selection of type {kind}, version {version}")));
        let rank = |c: &mut Cursor<'_>| match c.u32()? as usize {
            n @ 1..=MAX_RANK => Ok(n),
            n => format_error(format!("a selection has {n} dimensions")),
        };
        // Lists are no longer than the bytes that hold them.
        let fits = |c: &Cursor<'_>, count: u64, size: usize| {
            if count.checked_mul(size as u64).is_some_and(|n| n <= c.remaining() as u64) {
                Ok(())
            } else {
                format_error("a selection is longer than its bytes")
            }
        };
        let width = |c: &mut Cursor<'_>| match c.u8()? {
            n @ (2 | 4 | 8) => Ok(usize::from(n)),
            n => format_error(format!("a selection's numbers take {n} bytes")),
        };
        let place = |c: &mut Cursor<'_>, rank: usize, width: usize| (0..rank).map(|_| c.uint(width)).collect::<Result<Vec<u64>>>();
        match (kind, version) {
            (0 | 3, 1) => {
                c.skip(8)?;
                Ok(if kind == 0 { Self::None } else { Self::All })
            }
            (1, 1 | 2) => {
                let mut size = 4;
                if version == 1 {
                    c.skip(8)?;
                } else {
                    size = width(c)?;
                }
                let rank = rank(c)?;
                let count = c.uint(size)?;
                fits(c, count, rank * size)?;
                Ok(Self::Points((0..count).map(|_| place(c, rank, size)).collect::<Result<_>>()?))
            }
            (2, 1..=3) => {
                let (mut regular, mut size) = (false, 4);
                match version {
                    1 => c.skip(8)?,
                    2 => {
                        regular = c.u8()? & 1 != 0;
                        size = 8;
                        c.skip(4)?;
                    }
                    _ => {
                        regular = c.u8()? & 1 != 0;
                        size = width(c)?;
                    }
                }
                let rank = rank(c)?;
                if !regular {
                    let count = c.uint(size)?;
                    fits(c, count, 2 * rank * size)?;
                    let blocks = (0..count).map(|_| Ok((place(c, rank, size)?, place(c, rank, size)?)));
                    return Ok(Self::Blocks(blocks.collect::<Result<_>>()?));
                }
                let endless = u64::MAX >> (64 - 8 * size);
                let along = (0..rank).map(|_| {
                    let (start, stride) = (c.uint(size)?, c.uint(size)?);
                    let (count, block) = (c.uint(size)?, c.uint(size)?);
                    let limit = |n: u64| Some(n).filter(|&n| n != endless);
                    Ok(Along { start, stride, count: limit(count), block: limit(block) })
                });
                Ok(Self::Regular(along.collect::<Result<_>>()?))
            }
            _ => unknown(),
        }
    }

    /// The selected elements of an array of `shape`, in order.
    pub(crate) fn resolve(&self, shape: &[u64]) -> Result<Picked> {
        let picked = self.pick(shape)?;
        if let Picked::Grid(steps) = &picked
            && steps.iter().try_fold(1_u64, |n, s| n.checked_mul(s.total)).is_none()
        {
            return Err(Error::TooLarge("a selection of more elements than 64 bits count".into()));
        }
        Ok(picked)
    }

    fn pick(&self, shape: &[u64]) -> Result<Picked> {
        let outside = || Error::Format("a selection is outside its dataset".into());
        match self {
            Self::None => Ok(Picked::List { rank: shape.len().max(1), places: Vec::new() }),
            Self::All => Ok(Picked::Grid(shape.iter().map(|&n| Steps { start: 0, stride: n.max(1), block: n, total: n }).collect())),
            Self::Points(points) => {
                if points.iter().any(|p| p.len() != shape.len()) {
                    return Err(outside());
                }
                Ok(Picked::List { rank: shape.len(), places: points.concat() })
            }
            Self::Regular(along) => {
                if along.len() != shape.len() {
                    return Err(outside());
                }
                along.iter().zip(shape).map(|(along, &size)| along.clip(size)).collect::<Result<_>>().map(Picked::Grid)
            }
            Self::Blocks(blocks) => {
                let mut places: Vec<Vec<u64>> = Vec::new();
                for (first, last) in blocks {
                    let sizes = first.iter().zip(last).map(|(a, b)| b.checked_sub(*a)?.checked_add(1));
                    let sizes = sizes.collect::<Option<Vec<u64>>>().filter(|s| s.len() == shape.len());
                    let sizes = sizes.ok_or_else(outside)?;
                    let total = sizes.iter().try_fold(1_u64, |n, &d| n.checked_mul(d));
                    if total.is_none_or(|n| n + places.len() as u64 > MAX_LISTED) {
                        return Err(Error::Unsupported("an irregular selection of too many elements".into()));
                    }
                    let mut turn = vec![0; sizes.len()];
                    for _ in 0..total.unwrap_or(0) {
                        places.push(turn.iter().zip(first).map(|(n, at)| n + at).collect());
                        super::dataset::advance(&mut turn, |d| sizes.get(d).copied().unwrap_or(1));
                    }
                }
                places.sort_unstable();
                places.dedup();
                Ok(Picked::List { rank: shape.len(), places: places.concat() })
            }
        }
    }
}

impl Along {
    pub(crate) fn is_endless(&self) -> bool {
        self.count.is_none() || self.block.is_none()
    }

    /// The selection's elements: all of them, or for one without end those in the first `size`.
    pub(crate) fn clip(&self, size: u64) -> Result<Steps> {
        let left = size.saturating_sub(self.start);
        let block = self.block.unwrap_or(left);
        if self.count != Some(1) && self.stride < block.max(1) {
            return format_error("a selection's blocks overlap");
        }
        let stride = self.stride.max(block).max(1);
        let mut steps = Steps { start: self.start, stride, block, total: u64::MAX };
        steps.total = match self.count {
            Some(count) => count.checked_mul(block),
            None => Some(steps.before(size)),
        }
        .filter(|&n| n == 0 || (n - 1).checked_mul(stride).is_some_and(|n| n.checked_add(self.start).is_some()))
        .ok_or_else(|| Error::Format("a selection is past 64 bits".into()))?;
        Ok(steps)
    }

    /// The size along this dimension that holds exactly `len` elements of an endless selection.
    pub(crate) fn extent_of(&self, len: u64) -> u64 {
        let Some(last) = len.checked_sub(1) else { return 0 };
        match self.block {
            None => self.start.saturating_add(len),
            Some(0) => 0,
            Some(block) => self.start.saturating_add((last / block).saturating_mul(self.stride)).saturating_add(last % block + 1),
        }
    }
}

/// A regular selection along a dimension, with an end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Steps {
    pub start: u64,
    pub stride: u64,
    pub block: u64,
    /// The number of elements selected.
    pub total: u64,
}

impl Steps {
    /// How many selected elements are before `at`.
    pub fn before(&self, at: u64) -> u64 {
        let Some(within) = at.checked_sub(self.start) else { return 0 };
        let whole = (within / self.stride).saturating_mul(self.block);
        whole.saturating_add((within % self.stride).min(self.block)).min(self.total)
    }

    /// Where the `n`th selected element is.
    pub fn at(&self, n: u64) -> u64 {
        let block = self.block.max(1);
        self.start + n / block * self.stride + n % block
    }

    /// How many selected elements adjoin from the `n`th on.
    pub fn run(&self, n: u64) -> u64 {
        let left = self.total - n;
        if self.stride == self.block { left } else { left.min(self.block - n % self.block.max(1)) }
    }
}

/// The elements a selection picks, numbered in its order.
pub(crate) enum Picked {
    Grid(Vec<Steps>),
    List { rank: usize, places: Vec<u64> },
}

impl Picked {
    /// The place of the `n`th element, and how many from it on adjoin along the last dimension.
    pub fn place(&self, n: u64) -> Option<(Vec<u64>, u64)> {
        match self {
            Self::Grid(steps) => {
                let mut place = vec![0; steps.len()];
                let mut rest = n;
                let mut run = 1;
                for (d, (slot, along)) in place.iter_mut().zip(steps).enumerate().rev() {
                    let nth = rest.checked_rem(along.total)?;
                    rest /= along.total;
                    if d + 1 == steps.len() {
                        run = along.run(nth);
                    }
                    *slot = along.at(nth);
                }
                (rest == 0).then_some((place, run))
            }
            Self::List { rank, places } => {
                let start = usize::try_from(n).ok()?.checked_mul(*rank)?;
                Some((places.get(start..start + rank)?.to_vec(), 1))
            }
        }
    }
}
