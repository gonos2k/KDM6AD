//! Execute the ported conservative sedimentation and activation stages in sequence.
//!
//! Column state and forcing are bottom-first, as in the native host. The driver
//! reverses vertical order for falling transfers. Its surface export is the sum
//! of actual rain, snow, graupel and ice departures. Warm/cold transfer rates,
//! riming and the full subcycle coordinator have separate call boundaries.

use crate::activation::{apply_satadj_step, ActivationInput};
use crate::autodiff::{Tape, Var};
use crate::progb::{progb_param, ProgBParams};
use crate::satadj::SatAdjParams;
use crate::sedimentation::{
    conservative_substep, legacy_substep, ColumnInput, ColumnOutput, NumberCoordinate,
};
use crate::slope::{diagnose, SlopeInputs, SlopeOutputs, SlopeParams};
use crate::thermo::{compute_cpm, compute_denfac, compute_xl, ThermoParams};

pub type Fields<'g, const N: usize> = [Vec<Var<'g>>; N];

const TH: usize = 0;
const QV: usize = 1;
const QC: usize = 2;
const QR: usize = 3;
const QI: usize = 4;
const QS: usize = 5;
const QG: usize = 6;
const NCCN: usize = 7;
const NC: usize = 8;
const NI: usize = 9;
const NR: usize = 10;
const BG: usize = 11;
const RHO: usize = 0;
const PII: usize = 1;
const P: usize = 2;
const DZ: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SedimentationPolicy {
    /// Keep the legacy capped arrival and raw surface diagnostic.
    Legacy,
    /// Use actual paired transfers and normalize the first ice speed by layer thickness.
    ConservativeNormalized,
}

pub struct StageOutput<'g> {
    pub state: Fields<'g, 12>,
    pub rain_export: Var<'g>,
    pub snow_ice_export: Var<'g>,
    pub graupel_export: Var<'g>,
    pub total_export: Var<'g>,
    pub water_residual: Var<'g>,
    pub main_fall_steps: usize,
    pub ice_fall_steps: usize,
}

/// Run one sedimentation/activation interval with normalized ice speed.
///
/// All arithmetic inherits the same tape's precision and recording policy.
/// Dependent, state-derived fall rates are rediagnosed between substeps.
/// Discrete substep counts are selected from the forward CFL and held fixed
/// for first-order derivatives, as in the reference coordinator.
pub fn sediment_and_activate<'g>(
    tape: &'g Tape,
    initial: &Fields<'g, 12>,
    forcing: &Fields<'g, 4>,
    dt: f64,
    number: NumberCoordinate,
) -> Result<StageOutput<'g>, String> {
    let thermo = ThermoParams::default();
    let sat = SatAdjParams::default();
    run_interval(
        tape,
        initial,
        forcing,
        dt,
        number,
        SedimentationPolicy::ConservativeNormalized,
        |state, force, k| {
            let t = state[TH][k] * force[PII][k];
            let qv = state[QV][k];
            let adjusted = apply_satadj_step(
                tape,
                ActivationInput {
                    t,
                    qv,
                    qc: state[QC][k],
                    nc: state[NC][k],
                    nccn: state[NCCN][k].clamp(1.0e8, 2.0e10),
                    pressure: force[P][k],
                    density: force[RHO][k],
                    xl: compute_xl(t, &thermo),
                    cpm: compute_cpm(qv, &thermo),
                },
                &thermo,
                &sat,
                dt,
            );
            state[TH][k] = adjusted.t / force[PII][k];
            state[QV][k] = adjusted.qv;
            state[QC][k] = adjusted.qc;
            state[NC][k] = adjusted.nc;
            state[NCCN][k] = adjusted.nccn;
        },
    )
}

pub(crate) fn run_interval<'g>(
    tape: &'g Tape,
    initial: &Fields<'g, 12>,
    forcing: &Fields<'g, 4>,
    dt: f64,
    number: NumberCoordinate,
    policy: SedimentationPolicy,
    mut phase: impl FnMut(&mut Fields<'g, 12>, &Fields<'g, 4>, usize),
) -> Result<StageOutput<'g>, String> {
    let levels = initial[TH].len();
    if levels == 0 || !dt.is_finite() || dt <= 0. {
        return Err("expected a nonempty column and a positive finite cloud interval".into());
    }
    for field in initial.iter().chain(forcing) {
        if field.len() != levels
            || field
                .iter()
                .any(|&v| !tape.owns(v) || !v.value().is_finite() || v.value() < 0.)
        {
            return Err(
                "expected equal finite, nonnegative, same-tape state and forcing fields".into(),
            );
        }
    }
    if initial[TH].iter().any(|v| v.value() <= 0.)
        || forcing[PII]
            .iter()
            .chain(&forcing[P])
            .any(|v| v.value() <= 0.)
        || forcing[RHO]
            .iter()
            .chain(&forcing[DZ])
            .any(|v| v.value() < 1.0e-9)
    {
        return Err("temperature, pressure and layer mass inputs must be positive".into());
    }
    let thermo = ThermoParams::default();
    let slope = SlopeParams::default();
    let graupel = ProgBParams::default();
    let mut state: Fields<'g, 12> =
        std::array::from_fn(|i| initial[i].iter().rev().copied().collect());
    let force: Fields<'g, 4> = std::array::from_fn(|i| forcing[i].iter().rev().copied().collect());
    let legacy = policy == SedimentationPolicy::Legacy;
    reclamp_graupel(&mut state, graupel);
    let mut work = velocities(&state, &force, &thermo, &slope, graupel, true);
    let steps = |start: usize, end: usize| {
        let max = work[start..end]
            .iter()
            .flatten()
            .copied()
            .reduce(Var::max)
            .unwrap();
        (max * dt + 1.).value().floor().clamp(1., 100.) as usize
    };
    let main_count = steps(0, 4);
    let ice_count = steps(4, 6);
    let mut rain_export = tape.constant(0.);
    let mut snow_export = tape.constant(0.);
    let mut graupel_export = tape.constant(0.);
    let mut ice_export = tape.constant(0.);
    let zeros = vec![tape.constant(0.); levels];
    for step in 1..=main_count {
        let rain = fall(
            tape, &state[QR], &state[NR], &force, &work[0], &work[1], dt, main_count, step, number,
            policy,
        )?;
        let snow = fall(
            tape, &state[QS], &zeros, &force, &work[2], &zeros, dt, main_count, step, number,
            policy,
        )?;
        let hail = fall(
            tape, &state[QG], &zeros, &force, &work[3], &zeros, dt, main_count, step, number,
            policy,
        )?;
        // Graupel volume is a distinct, per-mass moment carried with its fall speed.
        let volume = fall(
            tape, &state[BG], &zeros, &force, &work[3], &zeros, dt, main_count, step, number,
            policy,
        )?;
        state[QR] = rain.mass;
        state[NR] = rain.number;
        state[QS] = snow.mass;
        state[QG] = hail.mass;
        state[BG] = volume.mass;
        rain_export = rain_export + rain.mass_surface_rate;
        snow_export = snow_export + snow.mass_surface_rate;
        graupel_export = graupel_export + hail.mass_surface_rate;
        reclamp_graupel(&mut state, graupel);
        work = velocities(
            &state,
            &force,
            &thermo,
            &slope,
            graupel,
            !legacy || step < main_count,
        );
    }
    for step in 1..=ice_count {
        let ice = fall(
            tape, &state[QI], &state[NI], &force, &work[4], &work[5], dt, ice_count, step, number,
            policy,
        )?;
        state[QI] = ice.mass;
        state[NI] = ice.number;
        ice_export = ice_export + ice.mass_surface_rate;
        if step < ice_count {
            work = velocities(&state, &force, &thermo, &slope, graupel, true);
        }
    }
    for k in 0..levels {
        phase(&mut state, &force, k);
    }
    state.iter_mut().for_each(|field| field.reverse());
    let snow_ice = snow_export + ice_export;
    // The reference accumulates bottom rates across substeps, then performs
    // its surface conversion once, with the same species association.
    let bottom = forcing[DZ][0];
    let surface = |fall: Var<'g>| fall.clamp(0., f64::INFINITY) * bottom / 1000. * dt * 1000.;
    let (rain_export, snow_ice_export, graupel_export, total_export) = (
        surface(rain_export),
        surface(snow_ice),
        surface(graupel_export),
        surface(rain_export + snow_export + graupel_export + ice_export),
    );
    let water_residual = total_export
        + (0..levels).fold(tape.constant(0.), |sum, k| {
            let change = (QV..=QG).fold(tape.constant(0.), |q, field| {
                q + (state[field][k] - initial[field][k])
            });
            sum + change * forcing[RHO][k] * forcing[DZ][k]
        });
    Ok(StageOutput {
        state,
        rain_export,
        snow_ice_export,
        graupel_export,
        total_export,
        water_residual,
        main_fall_steps: main_count,
        ice_fall_steps: ice_count,
    })
}

fn velocities<'g>(
    state: &Fields<'g, 12>,
    forcing: &Fields<'g, 4>,
    thermo: &ThermoParams,
    slope: &SlopeParams,
    graupel: ProgBParams,
    normalize_ice: bool,
) -> Fields<'g, 6> {
    let levels = state[TH].len();
    let mut work: Fields<'g, 6> = std::array::from_fn(|_| Vec::with_capacity(levels));
    for k in 0..levels {
        let density = forcing[RHO][k];
        let g = progb_param(state[QG][k], state[BG][k], graupel);
        let SlopeOutputs {
            rain,
            snow,
            graupel,
            ice,
            ..
        } = diagnose(
            SlopeInputs {
                qr: state[QR][k],
                qs: state[QS][k],
                qg: state[QG][k],
                qi: state[QI][k],
                nr: state[NR][k],
                ni: state[NI][k],
                density,
                density_factor: compute_denfac(density, thermo),
                temperature: state[TH][k] * forcing[PII][k],
                pidn0g: g.pidn0g,
                pvtg: g.pvtg,
                bvtg: g.bvtg,
                rslopegbmax: g.rslopegbmax,
            },
            slope,
        );
        let speed = [
            rain.mass_velocity,
            rain.number_velocity.expect("rain number fall rate"),
            snow.mass_velocity,
            graupel.mass_velocity,
            ice.mass_velocity,
            ice.number_velocity.expect("ice number fall rate"),
        ];
        for (species, (items, vt)) in work.iter_mut().zip(speed).enumerate() {
            items.push(if species < 4 || normalize_ice {
                vt / forcing[DZ][k]
            } else {
                vt
            });
        }
    }
    work
}

fn fall<'g>(
    tape: &'g Tape,
    mass: &[Var<'g>],
    number: &[Var<'g>],
    force: &Fields<'g, 4>,
    mass_work: &[Var<'g>],
    number_work: &[Var<'g>],
    dt: f64,
    mstep: usize,
    step: usize,
    coordinate: NumberCoordinate,
    policy: SedimentationPolicy,
) -> Result<ColumnOutput<'g>, String> {
    let input = ColumnInput {
        mass: mass.to_vec(),
        number: number.to_vec(),
        density: force[RHO].clone(),
        thickness: force[DZ].clone(),
        mass_work: mass_work.to_vec(),
        number_work: number_work.to_vec(),
        dt,
        mstep,
    };
    match policy {
        SedimentationPolicy::ConservativeNormalized => {
            conservative_substep(tape, &input, coordinate, step)
        }
        SedimentationPolicy::Legacy => {
            let out = legacy_substep(tape, &input, step)?;
            Ok(ColumnOutput {
                mass: out.mass,
                number: out.number,
                mass_surface: *out
                    .mass_fall
                    .last()
                    .expect("validated column has a bottom level"),
                number_surface: tape.constant(0.),
                mass_surface_rate: *out
                    .mass_fall
                    .last()
                    .expect("validated column has a bottom level"),
            })
        }
    }
}

fn reclamp_graupel<'g>(state: &mut Fields<'g, 12>, params: ProgBParams) {
    // The reference preamble always stores ProgB.bg. ProgB preserves the
    // incoming volume when inactive, and uses qg/rhox when either gate fires.
    for k in 0..state[QG].len() {
        state[BG][k] = progb_param(state[QG][k], state[BG][k], params).bg;
    }
}

#[cfg(test)]
mod graupel_reclamp_tests {
    use super::*;
    use crate::autodiff::Precision;

    #[test]
    fn preamble_keeps_inactive_volume_and_honors_volume_gate() {
        for precision in [Precision::F32, Precision::F64] {
            let tape = Tape::new(precision);
            let zero = tape.constant(0.);
            let bg = tape.input(4e-16);
            let mut state: Fields<'_, 12> = std::array::from_fn(|_| vec![zero, zero]);
            state[BG] = vec![bg, tape.constant(2e-15)];
            state[QG] = vec![zero, tape.constant(1e-10)];
            reclamp_graupel(&mut state, ProgBParams::default());
            assert_eq!(state[BG][0].value(), bg.value());
            assert!((state[BG][1].value() - (1e-10 / 900.)).abs() < 1e-19);
            assert_eq!(tape.jvp(&[(bg, 1.)], &[state[BG][0]]).unwrap(), vec![1.]);
        }
    }
}
