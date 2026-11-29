//! Fixed-slot f64 native-to-RTTOV profile boundary.

use crate::autodiff::{GraphMode, Precision, Tape, Var};
use crate::cloud_observation::{cloud_profiles, CloudInputs};
use crate::ffi::{input, range};
use crate::native_profile::{native_profiles, NativeColumn, ProfileConfig, Upper};
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OpticsArgsV1 {
    pub struct_size: u32,
    pub version: u32,
    pub levels: usize,
    pub ref_levels: usize,
    pub upper_count: usize,
    pub alpha: f64,
    pub t0: f64,
    pub kappa: f64,
    pub p0: f64,
    pub g: f64,
    pub xland: f64,
    pub ncmin_land: f64,
    pub ncmin_sea: f64,
    pub input: *const f64,
    pub input_len: usize,
    pub seed: *const f64,
    pub seed_len: usize,
    pub profile: *mut f64,
    pub profile_len: usize,
    pub gradient: *mut f64,
    pub gradient_len: usize,
}

/// Build one f64 native profile, with an optional profile-output pullback.
///
/// # Safety
/// The caller provides an aligned readable header and a full readable argument
/// struct when struct_size matches. Each nonempty buffer must be aligned and
/// valid for its declared length until this function returns. Output buffers
/// must be disjoint from each other and from the argument struct.
#[no_mangle]
pub unsafe extern "C" fn kdm6_rust_native_optics_v1(args: *const OpticsArgsV1) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if args.is_null()
            || !args.is_aligned()
            || unsafe { args.cast::<u32>().read() } != size_of::<OpticsArgsV1>() as u32
        {
            return Err(-1);
        }
        unsafe { evaluate(args.read()) }
    })) {
        Ok(Ok(())) => 0,
        Ok(Err(code)) => code,
        Err(_) => -3,
    }
}

unsafe fn evaluate(a: OpticsArgsV1) -> Result<(), i32> {
    let n = a.levels;
    let nr = a.ref_levels;
    let u = a.upper_count;
    let has_reference = u != 0;
    if a.version != 1
        || n < 2
        || (has_reference && (u < 2 || u > nr || nr < 2))
        || (!has_reference && nr != 0)
        || !matches!(a.xland, 1.0 | 2.0)
        || [a.ncmin_land, a.ncmin_sea]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.)
    {
        return Err(-1);
    }
    let native_words = n.checked_mul(12).and_then(|x| x.checked_add(1)).ok_or(-1)?;
    let ref_words = if has_reference {
        nr.checked_mul(4).and_then(|x| x.checked_add(1)).ok_or(-1)?
    } else {
        0
    };
    let profile_len = n
        .checked_add(u)
        .and_then(|x| x.checked_mul(9))
        .and_then(|x| x.checked_add(1))
        .ok_or(-1)?;
    let record = a.seed_len != 0;
    let expected_gradient = if record {
        n.checked_mul(7).ok_or(-1)?
    } else {
        0
    };
    if native_words.checked_add(ref_words) != Some(a.input_len)
        || a.profile_len != profile_len
        || (record && a.seed_len != profile_len)
        || a.gradient_len != expected_gradient
    {
        return Err(-1);
    }
    let p = range(a.profile, a.profile_len)?;
    let g = range(a.gradient, a.gradient_len)?;
    if p.0 < g.1 && g.0 < p.1 {
        return Err(-1);
    }
    let (profile, gradient) = {
        let values = unsafe { input(a.input, a.input_len)? };
        let seed = unsafe { input(a.seed, a.seed_len)? };
        if values.iter().chain(seed).any(|x| !x.is_finite()) {
            return Err(-1);
        }
        column(a, values, seed).map_err(|_| -2)?
    };
    if profile.len() != a.profile_len
        || gradient.len() != a.gradient_len
        || profile.iter().chain(&gradient).any(|x| !x.is_finite())
    {
        return Err(-2);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(profile.as_ptr(), a.profile, profile.len());
        if record {
            std::ptr::copy_nonoverlapping(gradient.as_ptr(), a.gradient, gradient.len());
        }
    }
    Ok(())
}

fn column(a: OpticsArgsV1, values: &[f64], seed: &[f64]) -> Result<(Vec<f64>, Vec<f64>), String> {
    let tape = Tape::with_mode(
        Precision::F64,
        if seed.is_empty() {
            GraphMode::ValueOnly
        } else {
            GraphMode::Record
        },
    );
    let n = a.levels;
    let field = |i: usize, meter: bool| -> Vec<Var<'_>> {
        values[i * n..(i + 1) * n]
            .iter()
            .map(|&x| {
                if meter {
                    tape.input(x)
                } else {
                    tape.constant(x)
                }
            })
            .collect()
    };
    let th = field(0, true);
    let qv = field(1, true);
    let pressure = field(2, false);
    let qc = field(3, true);
    let qi = field(4, true);
    let qs = field(5, true);
    let nc = field(6, true);
    let ni = field(7, true);
    let rho_d = field(8, false);
    let fnm = &values[9 * n..10 * n];
    let fnp = &values[10 * n..11 * n];
    let split = 12 * n + 1;
    let phi: Vec<_> = values[11 * n..split]
        .iter()
        .map(|&x| tape.constant(x))
        .collect();
    let r = a.ref_levels;
    let upper = if a.upper_count == 0 {
        None
    } else {
        let outer = &values[split..];
        Some(Upper {
            p_lay_hpa: &outer[..r],
            p_half_hpa: &outer[r..2 * r + 1],
            t_k: &outer[2 * r + 1..3 * r + 1],
            q_ppmv: &outer[3 * r + 1..],
            count: a.upper_count,
        })
    };
    let profiles = native_profiles(
        &tape,
        NativeColumn {
            thm_pert: &th,
            qv: &qv,
            p_center_pa: &pressure,
            phi_interfaces: &phi,
        },
        fnm,
        fnp,
        ProfileConfig {
            alpha: a.alpha,
            t0: a.t0,
            kappa: a.kappa,
            p0: a.p0,
            g: a.g,
        },
        upper,
    )?;
    let temperature: Vec<_> = profiles.t_lay.iter().rev().take(n).copied().collect();
    let land = a.xland == 1.;
    let ncmin = if land { a.ncmin_land } else { a.ncmin_sea };
    let clouds = cloud_profiles(
        &tape,
        CloudInputs {
            qc: &qc,
            qi: &qi,
            qs: &qs,
            nc_raw: &nc,
            ni_raw: &ni,
            rho_d: &rho_d,
            temperature_k: &temperature,
        },
        land,
        ncmin,
        a.upper_count,
    )?;
    let output: Vec<_> = [
        profiles.t_lay,
        profiles.q_lay,
        profiles.p_lay,
        profiles.p_half,
        clouds.clw,
        clouds.ciw,
        clouds.deff_liq,
        clouds.deff_ice,
        clouds.cfrac,
    ]
    .into_iter()
    .flatten()
    .collect();
    let gradient = if seed.is_empty() {
        Vec::new()
    } else {
        let seeds: Vec<_> = output.iter().copied().zip(seed.iter().copied()).collect();
        let inputs: Vec<_> = [th, qv, qc, qi, qs, nc, ni].into_iter().flatten().collect();
        tape.vjp(&seeds, &inputs).map_err(|e| e.to_string())?
    };
    Ok((output.iter().map(|v| v.value()).collect(), gradient))
}

/// Pull back one column's masked Huber objective through its external K.
///
/// # Safety
/// The caller provides aligned arrays of channels values for simulated and
/// observed, channels bytes for admitted, channels*profile_words doubles for
/// k, and a writable output of profile_words. Buffers remain valid for the
/// duration of the call.
#[no_mangle]
pub unsafe extern "C" fn kdm6_rust_rttov_k_pullback_v1(
    channels: usize,
    profile_words: usize,
    total_support: usize,
    simulated: *const f64,
    observed: *const f64,
    admitted: *const u8,
    k: *const f64,
    output: *mut f64,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        let n = channels.checked_mul(profile_words).ok_or(-1)?;
        if channels == 0 || channels > isize::MAX as usize || admitted.is_null() {
            return Err(-1);
        }
        range(output, profile_words)?;
        let seed = crate::observation::rttov_k_pullback(
            unsafe { input(simulated, channels)? },
            unsafe { input(observed, channels)? },
            unsafe { std::slice::from_raw_parts(admitted, channels) },
            total_support,
            unsafe { input(k, n)? },
            profile_words,
        )
        .map_err(|_| -2)?;
        unsafe { std::ptr::copy_nonoverlapping(seed.as_ptr(), output, profile_words) };
        Ok(())
    })) {
        Ok(Ok(())) => 0,
        Ok(Err(code)) => code,
        Err(_) => -3,
    }
}
