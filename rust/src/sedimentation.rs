//! Shared-face, opt-in conservative sedimentation for a single column.
//!
//! Levels are top-first. `mass_work` and `number_work` are the *normalized*
//! fall speeds `velocity / thickness` in s^-1. The caller chooses the number
//! coordinate explicitly. `PerVolume` follows the reference Δz measure, while
//! `PerDryMass` uses ρΔz and is a separate scientific alternative. Neither
//! path claims bitwise equivalence to the legacy sedimentation algorithm.

use crate::autodiff::{Tape, Var};

/// The number concentration coordinate determines its conserved column measure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NumberCoordinate {
    /// Number concentration per volume; column amount is Σ(number * Δz).
    PerVolume,
    /// Number mixing ratio per dry mass; column amount is Σ(number * ρ * Δz).
    PerDryMass,
}

/// One native column and its frozen substep schedule, ordered top to bottom.
///
/// `mass` is a water mixing ratio and `number` follows `number_coordinate`.
/// Work arrays are fixed over a column call. The substep APIs permit callers
/// to recompute them between steps.
/// `density` and `thickness` must be at least 1e-9, keeping reference
/// denominator guards inactive. `mstep` is the
/// column's integer substep count, determined by the caller's active branch.
pub struct ColumnInput<'g> {
    pub mass: Vec<Var<'g>>,
    pub number: Vec<Var<'g>>,
    pub density: Vec<Var<'g>>,
    pub thickness: Vec<Var<'g>>,
    pub mass_work: Vec<Var<'g>>,
    pub number_work: Vec<Var<'g>>,
    pub dt: f64,
    pub mstep: usize,
}

/// Updated concentrations and the actual bottom-boundary exports.
///
/// `mass_surface` is kg m^-2, and `number_surface` is number m^-2.
/// Surface exports are integrated amounts over `dt`, not rates.
pub struct ColumnOutput<'g> {
    pub mass: Vec<Var<'g>>,
    pub number: Vec<Var<'g>>,
    pub mass_surface: Var<'g>,
    pub number_surface: Var<'g>,
    /// Sum of reference bottom departure rates, before the surface conversion.
    pub mass_surface_rate: Var<'g>,
}

/// Run every active substep with a single actual transfer across each face.
///
/// At each substep, departure is capped by the donor's entry reservoir. The
/// receiving layer gets that same extensive amount in its own coordinate.
/// This matches the reference conservative-interface mass and PerVolume
/// number bookkeeping on positive finite inputs and normalized work arrays.
/// Input values at active cap boundaries have a branch-defined derivative.
pub fn conservative_column<'g>(
    tape: &'g Tape,
    input: &ColumnInput<'g>,
    number_coordinate: NumberCoordinate,
) -> Result<ColumnOutput<'g>, String> {
    run_column(tape, input, number_coordinate, None)
}

/// Execute the reference's one-indexed substep for this column. A substep
/// beyond `mstep` is inactive. The caller can recompute fall-speed work and
/// pass the updated state between calls while retaining the same divisor.
pub fn conservative_substep<'g>(
    tape: &'g Tape,
    input: &ColumnInput<'g>,
    number_coordinate: NumberCoordinate,
    substep: usize,
) -> Result<ColumnOutput<'g>, String> {
    if substep == 0 {
        return Err("substep numbering begins at one".into());
    }
    run_column(tape, input, number_coordinate, Some(substep))
}

fn run_column<'g>(
    tape: &'g Tape,
    input: &ColumnInput<'g>,
    number_coordinate: NumberCoordinate,
    substep: Option<usize>,
) -> Result<ColumnOutput<'g>, String> {
    validate_input(input)?;
    let levels = input.mass.len();
    let mut mass = input.mass.clone();
    let mut number = input.number.clone();
    let mut mass_surface = tape.constant(0.0);
    let mut number_surface = tape.constant(0.0);
    let mut mass_surface_rate = tape.constant(0.0);
    let divisor = input.mstep as f64;
    let active_steps = match substep {
        Some(n) if n > input.mstep => 0,
        Some(_) => 1,
        None => input.mstep,
    };
    for _ in 0..active_steps {
        let mut incoming_mass = tape.constant(0.0);
        let mut incoming_number = tape.constant(0.0);
        for k in 0..levels {
            let rho = input.density[k];
            let dz = input.thickness[k];
            let mass_metric = rho * dz;
            let number_metric = match number_coordinate {
                NumberCoordinate::PerVolume => dz,
                NumberCoordinate::PerDryMass => mass_metric,
            };
            // Preserve the reference order: falk, then the entry-capped amount.
            let mass_flux = rho * mass[k] * input.mass_work[k] / divisor;
            let mass_out = (mass_flux * input.dt / rho).min(mass[k]);
            let number_flux = number[k] * input.number_work[k] / divisor;
            let number_out = (number_flux * input.dt).min(number[k]);
            if k == 0 {
                mass[k] = mass[k] - mass_out;
                number[k] = number[k] - number_out;
            } else {
                mass[k] = mass[k] - mass_out + incoming_mass / mass_metric;
                number[k] = number[k] - number_out + incoming_number / number_metric;
            }
            if k + 1 == levels {
                mass_surface_rate = mass_surface_rate + mass_out * rho / input.dt;
            }
            incoming_mass = mass_out * mass_metric;
            incoming_number = number_out * number_metric;
        }
        mass_surface = mass_surface + incoming_mass;
        number_surface = number_surface + incoming_number;
    }
    Ok(ColumnOutput {
        mass,
        number,
        mass_surface,
        number_surface,
        mass_surface_rate,
    })
}

fn validate_input(input: &ColumnInput<'_>) -> Result<(), String> {
    let levels = input.mass.len();
    if levels == 0
        || input.number.len() != levels
        || input.density.len() != levels
        || input.thickness.len() != levels
        || input.mass_work.len() != levels
        || input.number_work.len() != levels
    {
        return Err("all sedimentation profiles must have the same nonzero length".into());
    }
    if !input.dt.is_finite() || input.dt <= 0.0 || input.mstep == 0 {
        return Err("dt and per-column substep count must be positive".into());
    }
    for k in 0..levels {
        let values = [
            input.mass[k],
            input.number[k],
            input.density[k],
            input.thickness[k],
            input.mass_work[k],
            input.number_work[k],
        ];
        if values.iter().any(|v| !v.value().is_finite())
            || input.mass[k].value() < 0.0
            || input.number[k].value() < 0.0
            || input.density[k].value() < 1e-9
            || input.thickness[k].value() < 1e-9
            || input.mass_work[k].value() < 0.0
            || input.number_work[k].value() < 0.0
        {
            return Err(format!("invalid sedimentation input at level {k}"));
        }
    }

    Ok(())
}

/// One legacy advection substep with its raw per-level falk rates.
/// Internal inflow is capped by the already updated upstream state. The raw
/// bottom diagnostic is not guaranteed to equal the actual amount removed.
/// Number uses the legacy Δz coordinate. All operations use the tape's one
/// global precision. The original mixed f32/f64 expression is not emulated.
pub struct LegacySubstepOutput<'g> {
    pub mass: Vec<Var<'g>>,
    pub number: Vec<Var<'g>>,
    /// Rates for this substep; the caller adds them to its fall accumulators.
    pub mass_fall: Vec<Var<'g>>,
    pub number_fall: Vec<Var<'g>>,
    /// Single-species raw surface diagnostic, in kg m^-2.
    pub mass_surface: Var<'g>,
}

/// Execute the one-indexed legacy substep on a top-first column. Work values
/// follow the reference's supplied work arrays. An inactive substep returns
/// unchanged states and zero rates.
pub fn legacy_substep<'g>(
    tape: &'g Tape,
    input: &ColumnInput<'g>,
    substep: usize,
) -> Result<LegacySubstepOutput<'g>, String> {
    validate_input(input)?;
    if substep == 0 {
        return Err("substep numbering begins at one".into());
    }
    let levels = input.mass.len();
    let zero = tape.constant(0.0);
    let mut mass = input.mass.clone();
    let mut number = input.number.clone();
    let mut mass_fall = vec![zero; levels];
    let mut number_fall = vec![zero; levels];
    if substep > input.mstep {
        return Ok(LegacySubstepOutput {
            mass,
            number,
            mass_fall,
            number_fall,
            mass_surface: zero,
        });
    }
    let divisor = input.mstep as f64;
    for k in 0..levels {
        let rho = input.density[k];
        let dz = input.thickness[k];
        let mass_flux = rho * mass[k] * input.mass_work[k] / divisor;
        let number_flux = number[k] * input.number_work[k] / divisor;
        mass_fall[k] = mass_flux;
        number_fall[k] = number_flux;
        if k == 0 {
            mass[k] = (mass[k] - mass_flux * input.dt / rho).maxf(0.0);
            number[k] = (number[k] - number_flux * input.dt).maxf(0.0);
        } else {
            let mass_out = (mass_flux * input.dt / rho).min(mass[k]);
            let number_out = (number_flux * input.dt).min(number[k]);
            let mass_in =
                (mass_fall[k - 1] * input.thickness[k - 1] / dz * input.dt / rho).min(mass[k - 1]);
            let number_in =
                (number_fall[k - 1] * input.thickness[k - 1] / dz * input.dt).min(number[k - 1]);
            mass[k] = (mass[k] - mass_out + mass_in).maxf(0.0);
            number[k] = (number[k] - number_out + number_in).maxf(0.0);
        }
    }
    // Match E5's single-species operation order, with DENR = 1000 kg m^-3.
    let mass_surface =
        mass_fall[levels - 1].maxf(0.0) * input.thickness[levels - 1] / 1000.0 * input.dt * 1000.0;
    Ok(LegacySubstepOutput {
        mass,
        number,
        mass_fall,
        number_fall,
        mass_surface,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Precision;

    fn column<'g>(tape: &'g Tape, q0: Var<'g>, coordinate: NumberCoordinate) -> ColumnOutput<'g> {
        let c = |x| tape.constant(x);
        conservative_column(
            tape,
            &ColumnInput {
                mass: vec![q0, c(0.15), c(0.05)],
                number: vec![c(20.0), c(12.0), c(5.0)],
                density: vec![c(0.4), c(0.7), c(1.1)],
                thickness: vec![c(700.0), c(500.0), c(300.0)],
                mass_work: vec![c(0.09), c(0.04), c(0.02)],
                number_work: vec![c(0.03), c(0.02), c(0.01)],
                dt: 20.0,
                mstep: 3,
            },
            coordinate,
        )
        .unwrap()
    }

    #[test]
    fn mass_and_both_number_coordinates_close_with_variable_metrics() {
        for coordinate in [NumberCoordinate::PerVolume, NumberCoordinate::PerDryMass] {
            let tape = Tape::new(Precision::F64);
            let out = column(&tape, tape.input(0.3), coordinate);
            let rho = [0.4, 0.7, 1.1];
            let dz = [700.0, 500.0, 300.0];
            let q0 = [0.3, 0.15, 0.05];
            let n0 = [20.0, 12.0, 5.0];
            let mut mass_delta = out.mass_surface.value();
            let mut number_delta = out.number_surface.value();
            for k in 0..3 {
                mass_delta += (out.mass[k].value() - q0[k]) * rho[k] * dz[k];
                let number_weight = dz[k]
                    * if coordinate == NumberCoordinate::PerDryMass {
                        rho[k]
                    } else {
                        1.0
                    };
                number_delta += (out.number[k].value() - n0[k]) * number_weight;
                assert!(out.mass[k].value() >= 0.0);
                assert!(out.number[k].value() >= 0.0);
            }
            assert!(mass_delta.abs() < 1e-11, "mass residual {mass_delta}");
            assert!(number_delta.abs() < 1e-10, "number residual {number_delta}");
        }
    }

    #[test]
    fn inactive_column_substep_preserves_state() {
        let tape = Tape::new(Precision::F64);
        let c = |x| tape.constant(x);
        let input = ColumnInput {
            mass: vec![c(0.2), c(0.1)],
            number: vec![c(4.0), c(2.0)],
            density: vec![c(0.5), c(1.0)],
            thickness: vec![c(800.0), c(400.0)],
            mass_work: vec![c(0.01), c(0.02)],
            number_work: vec![c(0.01), c(0.02)],
            dt: 20.0,
            mstep: 1,
        };
        let out = conservative_substep(&tape, &input, NumberCoordinate::PerVolume, 2).unwrap();
        assert_eq!(out.mass[0].value(), 0.2);
        assert_eq!(out.mass[1].value(), 0.1);
        assert_eq!(out.number[0].value(), 4.0);
        assert_eq!(out.number[1].value(), 2.0);
        assert_eq!(out.mass_surface.value(), 0.0);
        assert_eq!(out.number_surface.value(), 0.0);
    }

    #[test]
    fn legacy_donor_cap_loses_mass_that_shared_face_preserves() {
        for precision in [Precision::F64, Precision::F32] {
            let tape = Tape::new(precision);
            let c = |x| tape.constant(x);
            let input = ColumnInput {
                mass: vec![c(1.0), c(0.0)],
                number: vec![c(4.0), c(0.0)],
                density: vec![c(1.0), c(1.0)],
                thickness: vec![c(1.0), c(1.0)],
                mass_work: vec![c(0.075), c(0.0)],
                number_work: vec![c(0.075), c(0.0)],
                dt: 10.0,
                mstep: 1,
            };
            let old = legacy_substep(&tape, &input, 1).unwrap();
            let shared =
                conservative_substep(&tape, &input, NumberCoordinate::PerVolume, 1).unwrap();
            assert!((old.mass[0].value() - 0.25).abs() < 1e-6);
            assert!((old.mass[1].value() - 0.25).abs() < 1e-6);
            assert!((old.mass[0].value() + old.mass[1].value() - 0.5).abs() < 1e-6);
            assert!(
                (shared.mass[0].value() + shared.mass[1].value() + shared.mass_surface.value()
                    - 1.0)
                    .abs()
                    < 1e-6
            );
            assert!((old.number[0].value() + old.number[1].value() - 2.0).abs() < 1e-5);
        }
    }

    #[test]
    fn jvp_matches_centered_difference_away_from_switches() {
        let tape = Tape::new(Precision::F64);
        let x = tape.input(0.3);
        let out = column(&tape, x, NumberCoordinate::PerVolume);
        let derivative = tape
            .jvp(&[(x, 1.0)], &[out.mass[1], out.mass_surface])
            .unwrap();
        let value = |x0| {
            let t = Tape::new(Precision::F64);
            let result = column(&t, t.input(x0), NumberCoordinate::PerVolume);
            [result.mass[1].value(), result.mass_surface.value()]
        };
        let h = 1e-6;
        let plus = value(0.3 + h);
        let minus = value(0.3 - h);
        for k in 0..2 {
            let finite_difference = (plus[k] - minus[k]) / (2.0 * h);
            assert!((derivative[k] - finite_difference).abs() < 1e-7);
        }
    }
}
