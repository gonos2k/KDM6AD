//! Native KDM6 forward/AD driver. Graph recording and precision are tape policy.

use crate::autodiff::{Tape, Var};
use crate::coord_types::Layer;
use crate::coordinator::{advance_layer_with_reference, ProcessReference};
use crate::sedimentation::NumberCoordinate;
use crate::stages::{run_interval, Fields, SedimentationPolicy, StageOutput};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// None uses the source's maritime default and scalar number floor.
    pub land: Option<bool>,
    pub ncmin_land: f64,
    pub ncmin_sea: f64,
    pub sedimentation: SedimentationPolicy,
    pub number_coordinate: NumberCoordinate,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            land: None,
            ncmin_land: 0.,
            ncmin_sea: 0.,
            sedimentation: SedimentationPolicy::Legacy,
            number_coordinate: NumberCoordinate::PerVolume,
        }
    }
}

pub struct StepOutput<'g> {
    pub column: StageOutput<'g>,
    pub cloud_intervals: usize,
}

/// Run the KDM6 source ordering for one column. State and forcing use the
/// `layout` field order and the host's bottom-first vertical ordering.
/// Round-off and subgradient differences from the legacy mixed-precision
/// Fortran/C++ kernels are measured separately.
pub fn kdm6_step<'g>(
    tape: &'g Tape,
    initial: &Fields<'g, 12>,
    forcing: &Fields<'g, 4>,
    dt: f64,
    opts: Options,
) -> Result<StepOutput<'g>, String> {
    if !dt.is_finite()
        || [opts.ncmin_land, opts.ncmin_sea]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.)
    {
        return Err("dt and ncmin must be finite; ncmin must be nonnegative".into());
    }
    if opts.sedimentation == SedimentationPolicy::Legacy
        && opts.number_coordinate != NumberCoordinate::PerVolume
    {
        return Err("legacy sedimentation uses the volume-number coordinate".into());
    }
    let levels = initial[0].len();
    if levels == 0
        || initial.iter().chain(forcing).any(|a| {
            a.len() != levels || a.iter().any(|&v| !tape.owns(v) || !v.value().is_finite())
        })
    {
        return Err("expected complete, finite, same-tape native state and forcing fields".into());
    }
    let z = tape.constant(0.);
    let mut out = StageOutput {
        state: initial.clone(),
        rain_export: z,
        snow_ice_export: z,
        graupel_export: z,
        total_export: z,
        water_residual: z,
        main_fall_steps: 0,
        ice_fall_steps: 0,
    };
    if dt <= 0. {
        return Ok(StepOutput {
            column: out,
            cloud_intervals: 0,
        });
    }
    for field in 2..out.state.len() {
        for v in &mut out.state[field] {
            *v = match field {
                7 => v.clamp(1.0e8, 2.0e10),
                9 => v.clamp(0., 1.0e6),
                _ => v.maxf(0.),
            };
        }
    }
    let dt = tape.constant(dt).value();
    if !dt.is_finite() || dt <= 0. {
        return Err("dt is outside the chosen precision's positive finite range".into());
    }
    let interval_count = ((tape.constant(dt) / 120. + 0.5).value().floor() as usize).max(1);
    let interval = (tape.constant(dt) / interval_count as f64).value();
    let land = opts.land.unwrap_or(false);
    let ncmin = opts.land.map(|land| {
        if land {
            opts.ncmin_land.max(0.01)
        } else {
            opts.ncmin_sea.max(0.01)
        }
    });
    let reference = match opts.sedimentation {
        SedimentationPolicy::Legacy => ProcessReference::PythonOracle,
        SedimentationPolicy::ConservativeNormalized => ProcessReference::Lc05Paired,
    };
    for _ in 0..interval_count {
        let step = run_interval(
            tape,
            &out.state,
            forcing,
            interval,
            opts.number_coordinate,
            opts.sedimentation,
            |state, force, k| {
                let f = |i: usize| state[i][k];
                let p = force[1][k];
                let x = Layer {
                    t: f(0) * p,
                    qv: f(1),
                    qc: f(2),
                    qr: f(3),
                    qi: f(4),
                    qs: f(5),
                    qg: f(6),
                    nccn: f(7),
                    nc: f(8),
                    ni: f(9),
                    nr: f(10),
                    bg: f(11),
                };
                let y = advance_layer_with_reference(
                    tape,
                    x,
                    force[0][k],
                    force[2][k],
                    land,
                    ncmin,
                    interval,
                    reference,
                );
                let fields = [
                    y.t / p,
                    y.qv,
                    y.qc,
                    y.qr,
                    y.qi,
                    y.qs,
                    y.qg,
                    y.nccn,
                    y.nc,
                    y.ni,
                    y.nr,
                    y.bg,
                ];
                for (field, new) in state.iter_mut().zip(fields) {
                    field[k] = new;
                }
            },
        )?;
        out.state = step.state;
        out.rain_export = out.rain_export + step.rain_export;
        out.snow_ice_export = out.snow_ice_export + step.snow_ice_export;
        out.graupel_export = out.graupel_export + step.graupel_export;
        out.total_export = out.total_export + step.total_export;
        out.main_fall_steps += step.main_fall_steps;
        out.ice_fall_steps += step.ice_fall_steps;
    }
    out.water_residual = out.total_export
        + (0..levels).fold(z, |sum, k| {
            let water_change = (1..=6).fold(z, |change: Var<'g>, field| {
                change + (out.state[field][k] - initial[field][k])
            });
            sum + water_change * forcing[0][k] * forcing[3][k]
        });
    Ok(StepOutput {
        column: out,
        cloud_intervals: interval_count,
    })
}
