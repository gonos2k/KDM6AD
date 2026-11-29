//! The native KDM6ABI field order and Fortran <-> Rust batch permutation.

use std::fmt;

pub const STATE_FIELDS: [&str; 12] = [
    "th", "qv", "qc", "qr", "qi", "qs", "qg", "nccn", "nc", "ni", "nr", "bg",
];
pub const FORCING_FIELDS: [&str; 4] = ["rho", "pii", "p", "delz"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayoutError;

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected a nonempty native grid and a matching field length")
    }
}

impl std::error::Error for LayoutError {}

/// Native Fortran layout stores i fastest, followed by level and j.
/// Rust stores level fastest, with batch index i * j_extent + j.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeGrid {
    im: usize,
    levels: usize,
    jm: usize,
    size: usize,
}

impl NativeGrid {
    pub fn new(im: usize, levels: usize, jm: usize) -> Result<Self, LayoutError> {
        let size = im
            .checked_mul(levels)
            .and_then(|v| v.checked_mul(jm))
            .filter(|&v| v != 0)
            .ok_or(LayoutError)?;
        Ok(Self {
            im,
            levels,
            jm,
            size,
        })
    }

    pub fn columns(self) -> usize {
        self.im * self.jm
    }

    pub fn levels(self) -> usize {
        self.levels
    }

    pub fn size(self) -> usize {
        self.size
    }

    /// Map a Rust batch column to the corresponding Fortran (i,j) offset.
    pub fn native_column(self, column: usize) -> Result<usize, LayoutError> {
        if column >= self.columns() {
            return Err(LayoutError);
        }
        Ok(column / self.jm + self.im * (column % self.jm))
    }

    pub fn pack<T: Copy>(self, native: &[T]) -> Result<Vec<T>, LayoutError> {
        self.check(native.len())?;
        let mut packed = Vec::with_capacity(self.size);
        for i in 0..self.im {
            for j in 0..self.jm {
                for level in 0..self.levels {
                    packed.push(native[i + self.im * (level + self.levels * j)]);
                }
            }
        }
        Ok(packed)
    }

    pub fn unpack<T: Copy>(self, packed: &[T]) -> Result<Vec<T>, LayoutError> {
        self.check(packed.len())?;
        let mut native = Vec::with_capacity(self.size);
        for j in 0..self.jm {
            for level in 0..self.levels {
                for i in 0..self.im {
                    native.push(packed[level + self.levels * (j + self.jm * i)]);
                }
            }
        }
        Ok(native)
    }

    fn check(self, len: usize) -> Result<(), LayoutError> {
        (self.size == len).then_some(()).ok_or(LayoutError)
    }
}
