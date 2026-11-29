//! Rust entry point for host-shaped fields, with one independent tape per column.

use crate::autodiff::{GraphMode, Precision, Tape, Var};
use crate::layout::NativeGrid;
use crate::runtime::{kdm6_step, Options};
use crate::stages::Fields;

pub enum Request<'a> {
    Value,
    /// Directions for 12 state and 4 forcing fields, in that order.
    Jvp(&'a [f64]),
    /// Cotangents of the 12 output state fields.
    Vjp(&'a [f64]),
}

pub struct NativeOutput {
    pub state: Vec<f64>,
    /// Precipitation fields in Fortran column order, including total surface export.
    pub total_export: Vec<f64>,
    pub snow_ice_export: Vec<f64>,
    pub graupel_export: Vec<f64>,
    /// JVP has 12 fields; VJP has 12 state and 4 forcing fields.
    pub derivative: Option<Vec<f64>>,
}

/// Evaluate field-major, Fortran-ordered state and forcing buffers.
/// Optional XLAND follows Fortran (i,j) order. Other options apply to all columns.
pub fn evaluate(
    grid: NativeGrid,
    precision: Precision,
    state: &[f64],
    forcing: &[f64],
    xland: Option<&[f64]>,
    dt: f64,
    options: Options,
    request: Request<'_>,
) -> Result<NativeOutput, String> {
    let n = grid.size();
    let b = grid.columns();
    let k = grid.levels();
    if 12usize.checked_mul(n) != Some(state.len())
        || 4usize.checked_mul(n) != Some(forcing.len())
        || xland.is_some_and(|land| land.len() != b || land.iter().any(|value| !value.is_finite()))
    {
        return Err("native field length differs from the grid and field contract".into());
    }
    let seeds = match request {
        Request::Value => None,
        Request::Jvp(seeds) | Request::Vjp(seeds) => {
            let fields: usize = if matches!(request, Request::Jvp(_)) {
                16
            } else {
                12
            };
            if fields.checked_mul(n) != Some(seeds.len()) || seeds.iter().any(|v| !v.is_finite()) {
                return Err("invalid native derivative seed buffer".into());
            }
            Some(pack(grid, seeds)?)
        }
    };
    let packed_state = pack(grid, state)?;
    let packed_forcing = pack(grid, forcing)?;
    let mut output = vec![vec![0.; n]; 12];
    let sensitivity_fields = match request {
        Request::Value => 0,
        Request::Jvp(_) => 12,
        Request::Vjp(_) => 16,
    };
    let mut sensitivity = vec![vec![0.; n]; sensitivity_fields];
    let mut total_export = vec![0.; b];
    let mut snow_ice_export = vec![0.; b];
    let mut graupel_export = vec![0.; b];
    for col in 0..b {
        let source_col = grid.native_column(col).map_err(|e| e.to_string())?;
        let start = col * k;
        let end = start + k;
        let tape = Tape::with_mode(
            precision,
            if seeds.is_some() {
                GraphMode::Record
            } else {
                GraphMode::ValueOnly
            },
        );
        let as_input = |field: &[f64]| {
            field[start..end]
                .iter()
                .map(|&v| tape.input(v))
                .collect::<Vec<_>>()
        };
        let s: Fields<12> = std::array::from_fn(|i| as_input(&packed_state[i]));
        let f: Fields<4> = std::array::from_fn(|i| as_input(&packed_forcing[i]));
        let opts = Options {
            land: xland.map(|flags| flags[source_col] < 1.5).or(options.land),
            ..options
        };
        let result = kdm6_step(&tape, &s, &f, dt, opts)
            .map_err(|e| format!("native column {source_col}: {e}"))?
            .column;
        for (dst, src) in output.iter_mut().zip(&result.state) {
            for (out, v) in dst[start..end].iter_mut().zip(src) {
                *out = v.value();
            }
        }
        total_export[source_col] = result.total_export.value();
        snow_ice_export[source_col] = result.snow_ice_export.value();
        graupel_export[source_col] = result.graupel_export.value();
        if let Some(seeds) = &seeds {
            let inputs: Vec<Var<'_>> = s.iter().chain(&f).flatten().copied().collect();
            let outputs: Vec<Var<'_>> = result.state.iter().flatten().copied().collect();
            let directions = seeds
                .iter()
                .flat_map(|field| field[start..end].iter().copied());
            let derivative = match request {
                Request::Jvp(_) => tape.jvp(
                    &inputs.iter().copied().zip(directions).collect::<Vec<_>>(),
                    &outputs,
                ),
                Request::Vjp(_) => tape.vjp(
                    &outputs.iter().copied().zip(directions).collect::<Vec<_>>(),
                    &inputs,
                ),
                Request::Value => unreachable!(),
            }
            .map_err(|e| e.to_string())?;
            for (field, segment) in sensitivity.iter_mut().zip(derivative.chunks_exact(k)) {
                field[start..end].copy_from_slice(segment);
            }
        }
    }
    Ok(NativeOutput {
        state: unpack(grid, output)?,
        total_export,
        snow_ice_export,
        graupel_export,
        derivative: if sensitivity_fields == 0 {
            None
        } else {
            Some(unpack(grid, sensitivity)?)
        },
    })
}

fn pack(grid: NativeGrid, buffer: &[f64]) -> Result<Vec<Vec<f64>>, String> {
    buffer
        .chunks_exact(grid.size())
        .map(|field| grid.pack(field).map_err(|e| e.to_string()))
        .collect()
}

fn unpack(grid: NativeGrid, fields: Vec<Vec<f64>>) -> Result<Vec<f64>, String> {
    let mut native = Vec::new();
    for field in fields {
        native.extend(grid.unpack(&field).map_err(|e| e.to_string())?);
    }
    Ok(native)
}
