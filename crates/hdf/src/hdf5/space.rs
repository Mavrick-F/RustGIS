//! Dataspaces: how many elements there are along each dimension.

use super::file::Shared;
use crate::{Error, Result, format_error};

pub(crate) const MAX_RANK: usize = 32;

/// The shape of a dataset or an attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dataspace {
    /// No elements at all.
    Null,
    /// One element, with no dimensions.
    Scalar,
    /// An array. `max` has a dimension's largest size, or none where it may grow without end.
    Simple { shape: Vec<u64>, max: Vec<Option<u64>> },
}

impl Dataspace {
    pub(crate) fn parse(shared: &Shared, message: &[u8]) -> Result<Self> {
        let mut c = shared.cursor(message);
        let version = c.u8()?;
        let rank = usize::from(c.u8()?);
        let flags = c.u8()?;
        match version {
            1 => c.skip(5)?,
            2 => match c.u8()? {
                0 => return Ok(Self::Scalar),
                1 => {}
                2 => return Ok(Self::Null),
                kind => return Err(Error::Unsupported(format!("a dataspace of the unknown type {kind}"))),
            },
            v => return Err(Error::Unsupported(format!("dataspace version {v} isn't one this reader knows"))),
        }
        if rank > MAX_RANK {
            return format_error(format!("a dataspace has {rank} dimensions, more than HDF5 allows"));
        }
        if rank == 0 {
            return Ok(Self::Scalar);
        }
        let shape = (0..rank).map(|_| c.length()).collect::<Result<Vec<u64>>>()?;
        let max = if flags & 1 != 0 {
            let unlimited = u64::MAX >> (64 - 8 * u32::from(shared.widths.length));
            (0..rank).map(|_| Ok(Some(c.length()?).filter(|&n| n != unlimited))).collect::<Result<_>>()?
        } else {
            shape.iter().copied().map(Some).collect()
        };
        Ok(Self::Simple { shape, max })
    }

    /// The size along each dimension; empty for a scalar and for no elements.
    pub fn shape(&self) -> &[u64] {
        match self {
            Self::Simple { shape, .. } => shape,
            Self::Null | Self::Scalar => &[],
        }
    }

    /// The largest size along each dimension, none for one without a limit.
    pub fn max_shape(&self) -> &[Option<u64>] {
        match self {
            Self::Simple { max, .. } => max,
            Self::Null | Self::Scalar => &[],
        }
    }

    /// The number of elements, or none when it's past 64 bits.
    pub fn len(&self) -> Option<u64> {
        match self {
            Self::Null => Some(0),
            Self::Scalar => Some(1),
            Self::Simple { shape, .. } if shape.contains(&0) => Some(0),
            Self::Simple { shape, .. } => shape.iter().try_fold(1_u64, |n, &d| n.checked_mul(d)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}
