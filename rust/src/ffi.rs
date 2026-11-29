//! Versioned Rust-only C boundary. Every invocation owns its differentiation tape.

use crate::autodiff::Precision;
use crate::layout::NativeGrid;
use crate::native::{evaluate, Request};
use crate::runtime::Options;
use crate::sedimentation::NumberCoordinate;
use crate::stages::SedimentationPolicy;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ArgsV1 {
    pub struct_size: u32,
    pub version: u32,
    pub im: usize,
    pub levels: usize,
    pub jm: usize,
    pub dt: f64,
    pub ncmin_land: f64,
    pub ncmin_sea: f64,
    pub precision: u32,
    pub mode: u32,
    pub sedimentation: u32,
    pub number_coordinate: u32,
    pub state: *const f64,
    pub state_len: usize,
    pub forcing: *const f64,
    pub forcing_len: usize,
    pub xland: *const f64,
    pub xland_len: usize,
    pub seed: *const f64,
    pub seed_len: usize,
    pub output: *mut f64,
    pub output_len: usize,
    pub sensitivity: *mut f64,
    pub sensitivity_len: usize,
    pub precipitation: *mut f64,
    pub precipitation_len: usize,
}

/// Run one call using the explicit Rust ABI v1.
///
/// # Safety
/// The caller supplies a readable ABI header, a fully readable `ArgsV1`
/// when its declared length is sufficient, and valid aligned read/write
/// buffers for every nonzero length. Retain all buffers through this call.
/// Outputs are disjoint from each other and from the argument struct.
#[no_mangle]
pub unsafe extern "C" fn kdm6_rust_eval_v1(args: *const ArgsV1) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if args.is_null() || !args.is_aligned() {
            return Err(-1);
        }
        // Read only the leading size field until the caller size is known.
        if unsafe { args.cast::<u32>().read() } != size_of::<ArgsV1>() as u32 {
            return Err(-1);
        }
        let args = unsafe { args.read() };
        unsafe { evaluate_args(args) }
    })) {
        Ok(Ok(())) => 0,
        Ok(Err(code)) => code,
        Err(_) => -3,
    }
}

unsafe fn evaluate_args(args: ArgsV1) -> Result<(), i32> {
    let grid = NativeGrid::new(args.im, args.levels, args.jm).map_err(|_| -1)?;
    let (n, b) = (grid.size(), grid.columns());
    let state_len = n.checked_mul(12).ok_or(-1)?;
    let forcing_len = n.checked_mul(4).ok_or(-1)?;
    let joint_len = n.checked_mul(16).ok_or(-1)?;
    let precision = match args.precision {
        1 => Precision::F32,
        2 => Precision::F64,
        _ => return Err(-1),
    };
    let policy = match args.sedimentation {
        0 => SedimentationPolicy::Legacy,
        2 => SedimentationPolicy::ConservativeNormalized,
        _ => return Err(-1),
    };
    let coordinate = match args.number_coordinate {
        0 => NumberCoordinate::PerVolume,
        1 => NumberCoordinate::PerDryMass,
        _ => return Err(-1),
    };
    let (seed_len, sensitivity_len) = match args.mode {
        0 => (0, 0),
        1 => (joint_len, state_len),
        2 => (state_len, joint_len),
        _ => return Err(-1),
    };
    if args.version != 1
        || args.state_len != state_len
        || args.forcing_len != forcing_len
        || args.seed_len != seed_len
        || args.sensitivity_len != sensitivity_len
        || args.output_len != state_len
        || (args.xland_len != 0 && args.xland_len != b)
        || (args.precipitation_len != 0 && b.checked_mul(3) != Some(args.precipitation_len))
        || !args.dt.is_finite()
        || [args.ncmin_land, args.ncmin_sea]
            .iter()
            .any(|x| !x.is_finite() || *x < 0.)
        || (policy == SedimentationPolicy::Legacy && coordinate != NumberCoordinate::PerVolume)
    {
        return Err(-1);
    }
    let a = range(args.output, args.output_len)?;
    let c = range(args.sensitivity, args.sensitivity_len)?;
    let d = range(args.precipitation, args.precipitation_len)?;
    for (x, y) in [(a, c), (a, d), (c, d)] {
        if x.0 < y.1 && y.0 < x.1 {
            return Err(-1);
        }
    }
    let result = {
        // Native evaluate creates owned results; all input borrows end here
        // before writing any output, so in-place input/output reuse is safe.
        let state = unsafe { input(args.state, args.state_len)? };
        let forcing = unsafe { input(args.forcing, args.forcing_len)? };
        let seed = unsafe { input(args.seed, args.seed_len)? };
        let xland = unsafe { input(args.xland, args.xland_len)? };
        let req = match args.mode {
            0 => Request::Value,
            1 => Request::Jvp(seed),
            2 => Request::Vjp(seed),
            _ => unreachable!(),
        };
        evaluate(
            grid,
            precision,
            state,
            forcing,
            (!xland.is_empty()).then_some(xland),
            args.dt,
            Options {
                land: None,
                ncmin_land: args.ncmin_land,
                ncmin_sea: args.ncmin_sea,
                sedimentation: policy,
                number_coordinate: coordinate,
            },
            req,
        )
        .map_err(|_| -2)?
    };
    let precipitation = [
        result.total_export,
        result.snow_ice_export,
        result.graupel_export,
    ]
    .concat();
    if result
        .state
        .iter()
        .chain(&precipitation)
        .chain(result.derivative.iter().flatten())
        .any(|v| !v.is_finite())
    {
        return Err(-2);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(result.state.as_ptr(), args.output, state_len);
        if let Some(ds) = result.derivative {
            std::ptr::copy_nonoverlapping(ds.as_ptr(), args.sensitivity, sensitivity_len);
        }
        if args.precipitation_len != 0 {
            std::ptr::copy_nonoverlapping(
                precipitation.as_ptr(),
                args.precipitation,
                precipitation.len(),
            );
        }
    }
    Ok(())
}

pub(crate) fn range(ptr: *const f64, count: usize) -> Result<(usize, usize), i32> {
    if count == 0 {
        return if ptr.is_null() { Ok((0, 0)) } else { Err(-1) };
    }
    let bytes = count.checked_mul(size_of::<f64>()).ok_or(-1)?;
    if ptr.is_null() || !ptr.is_aligned() || bytes > isize::MAX as usize {
        return Err(-1);
    }
    let start = ptr as usize;
    Ok((start, start.checked_add(bytes).ok_or(-1)?))
}

pub(crate) unsafe fn input<'a>(ptr: *const f64, count: usize) -> Result<&'a [f64], i32> {
    range(ptr, count)?;
    if count == 0 {
        return Ok(&[]);
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, count) })
}

/// Compute fixed-slot rates in field-major (2, column, level) order.
///
/// # Safety
/// The caller provides aligned, valid arrays of 2*columns*levels entries for
/// gradient, cumulative and output, columns*levels entries for vapor, and
/// columns bytes for active. Keep all regions valid until the call returns.
#[no_mangle]
pub unsafe extern "C" fn kdm6_rust_proposal_v1(
    columns: usize,
    levels: usize,
    gradient: *const f64,
    vapor: *const f64,
    cumulative: *const f64,
    active: *const u8,
    step_scale: f64,
    dt: f64,
    output: *mut f64,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        let count = columns.checked_mul(levels).ok_or(-1)?;
        let joint = count.checked_mul(2).ok_or(-1)?;
        if count == 0 || active.is_null() || columns > isize::MAX as usize {
            return Err(-1);
        }
        range(output, joint)?;
        let rates = {
            let gradient = unsafe { input(gradient, joint)? };
            let vapor = unsafe { input(vapor, count)? };
            let cumulative = unsafe { input(cumulative, joint)? };
            let active = unsafe { std::slice::from_raw_parts(active, columns) };
            crate::assimilation::proposal_rates(crate::assimilation::ProposalInput {
                levels,
                gradient,
                initial_vapor: vapor,
                cumulative,
                active,
                step_scale,
                dt,
            })
            .map_err(|_| -2)?
        };
        unsafe { std::ptr::copy_nonoverlapping(rates.as_ptr(), output, joint) };
        Ok(())
    })) {
        Ok(Ok(())) => 0,
        Ok(Err(code)) => code,
        Err(_) => -3,
    }
}
