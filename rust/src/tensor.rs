//! Owned, dynamically shaped tapes of numerical variables.

use crate::autodiff::{Tape, Var};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TensorError {
    ShapeOverflow,
    LengthMismatch,
    Broadcast,
    InvalidAxis,
    InvalidPermutation,
    OutOfBounds,
    ForeignTape,
}

impl fmt::Display for TensorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ShapeOverflow => "tensor shape exceeds addressable length",
            Self::LengthMismatch => "shape and element count differ",
            Self::Broadcast => "tensor dimensions cannot be broadcast",
            Self::InvalidAxis => "axis is outside the tensor rank",
            Self::InvalidPermutation => "axes must be a permutation of the tensor rank",
            Self::OutOfBounds => "tensor index is out of bounds",
            Self::ForeignTape => "tensor contains variables from another tape",
        })
    }
}

impl std::error::Error for TensorError {}

type Result<T> = std::result::Result<T, TensorError>;

#[derive(Clone)]
pub struct Tensor<'g> {
    tape: &'g Tape,
    shape: Vec<usize>,
    strides: Vec<usize>,
    entries: Vec<Var<'g>>,
}

impl<'g> Tensor<'g> {
    /// Construct row-major inputs or constants on the execution's tape.
    pub fn from_values(
        tape: &'g Tape,
        shape: &[usize],
        values: &[f64],
        requires_grad: bool,
    ) -> Result<Self> {
        let (strides, size) = layout(shape)?;
        if values.len() != size {
            return Err(TensorError::LengthMismatch);
        }
        let entries = values
            .iter()
            .map(|&value| {
                if requires_grad {
                    tape.input(value)
                } else {
                    tape.constant(value)
                }
            })
            .collect();
        Ok(Self::from_layout(tape, shape.to_vec(), strides, entries))
    }

    pub fn from_vars(tape: &'g Tape, shape: &[usize], entries: Vec<Var<'g>>) -> Result<Self> {
        let (strides, size) = layout(shape)?;
        if entries.len() != size {
            return Err(TensorError::LengthMismatch);
        }
        if entries.iter().any(|&entry| !tape.owns(entry)) {
            return Err(TensorError::ForeignTape);
        }
        Ok(Self::from_layout(tape, shape.to_vec(), strides, entries))
    }

    fn from_layout(
        tape: &'g Tape,
        shape: Vec<usize>,
        strides: Vec<usize>,
        entries: Vec<Var<'g>>,
    ) -> Self {
        Self {
            tape,
            shape,
            strides,
            entries,
        }
    }

    pub fn shape(&self) -> &[usize] {
        &self.shape
    }

    pub fn vars(&self) -> &[Var<'g>] {
        &self.entries
    }

    pub fn values(&self) -> Vec<f64> {
        self.entries.iter().map(|v| v.value()).collect()
    }

    pub fn get(&self, indices: &[usize]) -> Result<Var<'g>> {
        if indices.len() != self.shape.len() || indices.iter().zip(&self.shape).any(|(i, n)| i >= n)
        {
            return Err(TensorError::OutOfBounds);
        }
        let index: usize = indices.iter().zip(&self.strides).map(|(i, s)| i * s).sum();
        Ok(self.entries[index])
    }

    pub fn reshape(mut self, shape: &[usize]) -> Result<Self> {
        let (strides, size) = layout(shape)?;
        if size != self.entries.len() {
            return Err(TensorError::LengthMismatch);
        }
        self.shape = shape.to_vec();
        self.strides = strides;
        Ok(self)
    }

    pub fn map(&self, op: impl FnMut(Var<'g>) -> Var<'g>) -> Result<Self> {
        let entries = self.entries.iter().copied().map(op).collect();
        Self::from_vars(self.tape, &self.shape, entries)
    }

    pub fn zip_map(
        &self,
        other: &Self,
        mut op: impl FnMut(Var<'g>, Var<'g>) -> Var<'g>,
    ) -> Result<Self> {
        self.check_tape(other)?;
        let shape = broadcast_shape(&self.shape, &other.shape)?;
        let (strides, size) = layout(&shape)?;
        let left = self.broadcast_strides(&shape);
        let right = other.broadcast_strides(&shape);
        let entries = (0..size)
            .map(|i| {
                op(
                    self.entries[offset(i, &shape, &strides, &left)],
                    other.entries[offset(i, &shape, &strides, &right)],
                )
            })
            .collect();
        Self::from_vars(self.tape, &shape, entries)
    }

    pub fn broadcast_to(&self, shape: &[usize]) -> Result<Self> {
        if broadcast_shape(&self.shape, shape)? != shape {
            return Err(TensorError::Broadcast);
        }
        let (strides, size) = layout(shape)?;
        let source = self.broadcast_strides(shape);
        let entries = (0..size)
            .map(|i| self.entries[offset(i, shape, &strides, &source)])
            .collect();
        Ok(Self::from_layout(
            self.tape,
            shape.to_vec(),
            strides,
            entries,
        ))
    }

    pub fn permute(&self, axes: &[usize]) -> Result<Self> {
        let rank = self.shape.len();
        let mut seen = vec![false; rank];
        if axes.len() != rank
            || axes
                .iter()
                .any(|&axis| axis >= rank || std::mem::replace(&mut seen[axis], true))
        {
            return Err(TensorError::InvalidPermutation);
        }
        let shape: Vec<_> = axes.iter().map(|&axis| self.shape[axis]).collect();
        let source: Vec<_> = axes.iter().map(|&axis| self.strides[axis]).collect();
        let (strides, size) = layout(&shape)?;
        let entries = (0..size)
            .map(|i| self.entries[offset(i, &shape, &strides, &source)])
            .collect();
        Ok(Self::from_layout(self.tape, shape, strides, entries))
    }

    /// Gather along an axis. Repeated indices share tape nodes and accumulate in reverse mode.
    pub fn index_select(&self, axis: usize, indices: &[usize]) -> Result<Self> {
        let n = *self.shape.get(axis).ok_or(TensorError::InvalidAxis)?;
        if indices.iter().any(|&i| i >= n) {
            return Err(TensorError::OutOfBounds);
        }
        let mut shape = self.shape.clone();
        shape[axis] = indices.len();
        let (strides, size) = layout(&shape)?;
        let mut source = self.strides.clone();
        let source_stride = std::mem::replace(&mut source[axis], 0);
        let entries = (0..size)
            .map(|i| {
                let index = indices[(i / strides[axis]) % shape[axis]];
                self.entries[offset(i, &shape, &strides, &source) + index * source_stride]
            })
            .collect();
        Ok(Self::from_layout(self.tape, shape, strides, entries))
    }

    pub fn sum(&self) -> Var<'g> {
        self.entries
            .iter()
            .fold(self.tape.constant(0.), |total, &value| total + value)
    }

    pub fn sum_axis(&self, axis: usize) -> Result<Self> {
        if axis >= self.shape.len() {
            return Err(TensorError::InvalidAxis);
        }
        let mut shape = self.shape.clone();
        let n = shape.remove(axis);
        let mut source = self.strides.clone();
        let step = source.remove(axis);
        let (strides, size) = layout(&shape)?;
        let entries = (0..size)
            .map(|i| {
                let base = offset(i, &shape, &strides, &source);
                (0..n).fold(self.tape.constant(0.), |total, k| {
                    total + self.entries[base + k * step]
                })
            })
            .collect();
        Ok(Self::from_layout(self.tape, shape, strides, entries))
    }

    pub fn select(mask: &[bool], yes: &Self, no: &Self) -> Result<Self> {
        yes.check_tape(no)?;
        let shape = broadcast_shape(&yes.shape, &no.shape)?;
        let (strides, size) = layout(&shape)?;
        if mask.len() != size {
            return Err(TensorError::LengthMismatch);
        }
        let yes_stride = yes.broadcast_strides(&shape);
        let no_stride = no.broadcast_strides(&shape);
        let entries = mask
            .iter()
            .enumerate()
            .map(|(i, &take_yes)| {
                if take_yes {
                    yes.entries[offset(i, &shape, &strides, &yes_stride)]
                } else {
                    no.entries[offset(i, &shape, &strides, &no_stride)]
                }
            })
            .collect();
        Ok(Self::from_layout(yes.tape, shape, strides, entries))
    }

    fn check_tape(&self, other: &Self) -> Result<()> {
        if !std::ptr::eq(self.tape, other.tape) {
            return Err(TensorError::ForeignTape);
        }
        Ok(())
    }

    fn broadcast_strides(&self, target: &[usize]) -> Vec<usize> {
        let prefix = target.len() - self.shape.len();
        let mut strides = vec![0; target.len()];
        for (i, &n) in self.shape.iter().enumerate() {
            if n != 1 {
                strides[prefix + i] = self.strides[i];
            }
        }
        strides
    }
}

fn layout(shape: &[usize]) -> Result<(Vec<usize>, usize)> {
    let mut strides = vec![0; shape.len()];
    let mut size: usize = 1;
    for (i, &n) in shape.iter().enumerate().rev() {
        strides[i] = size;
        size = size.checked_mul(n).ok_or(TensorError::ShapeOverflow)?;
    }
    Ok((strides, size))
}

fn broadcast_shape(a: &[usize], b: &[usize]) -> Result<Vec<usize>> {
    let n = a.len().max(b.len());
    let mut shape = vec![1; n];
    for (k, out) in shape.iter_mut().rev().enumerate() {
        let a = a.len().checked_sub(k + 1).map_or(1, |i| a[i]);
        let b = b.len().checked_sub(k + 1).map_or(1, |i| b[i]);
        *out = match (a, b) {
            (1, rest) | (rest, 1) => rest,
            (a, b) if a == b => a,
            _ => return Err(TensorError::Broadcast),
        };
    }
    Ok(shape)
}

fn offset(index: usize, shape: &[usize], strides: &[usize], source: &[usize]) -> usize {
    shape
        .iter()
        .zip(strides)
        .zip(source)
        .map(|((&n, &stride), &source_stride)| ((index / stride) % n) * source_stride)
        .sum()
}
