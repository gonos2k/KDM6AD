//! Scalar saturation adjustment rate with piecewise tape derivatives.
//!
//! The returned rate transfers vapor to cloud water when positive. The caller
//! owns state updates and any cloud-number return at complete evaporation.

use crate::autodiff::{Tape, Var};

#[derive(Clone, Copy, Debug)]
pub struct SatAdjParams {
    pub rv: f64,
    pub qmin: f64,
}

impl Default for SatAdjParams {
    fn default() -> Self {
        Self {
            rv: 461.6,
            qmin: 1.0e-15,
        }
    }
}

/// Return the condensation or evaporation rate in kg kg⁻¹ s⁻¹.
///
/// The sign and cloud-water tests select the executed branch. At exactly zero
/// work, or with no cloud available for evaporation, the derivative is zero.
/// The caller must supply a positive finite `dtcld` in seconds.
pub fn saturation_adjustment<'g>(
    tape: &'g Tape,
    t: Var<'g>,
    q: Var<'g>,
    qc: Var<'g>,
    qs1: Var<'g>,
    xl: Var<'g>,
    cpm: Var<'g>,
    params: &SatAdjParams,
    dtcld: f64,
) -> Var<'g> {
    assert!(
        dtcld.is_finite() && dtcld > 0.0,
        "dtcld must be positive and finite"
    );
    let t_safe = t.clamp(1.0, f64::INFINITY);
    // Preserve the source association: (((xl*xl)/(rv*cpm))*qs1)/(t*t).
    let denom = 1.0 + xl * xl / (params.rv * cpm) * qs1 / (t_safe * t_safe);
    let work1 = (q.maxf(params.qmin) - qs1) / denom;
    if work1.value() > 0.0 {
        work1.min(q.maxf(0.0)) / dtcld
    } else if work1.value() < 0.0 && qc.value() > 0.0 {
        work1.max(-qc) / dtcld
    } else {
        tape.constant(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::{Precision, Tape};
    use crate::thermo::{compute_cpm, compute_qs_water, compute_xl, ThermoParams};

    #[test]
    fn condensation_evaporation_and_clear_branches_match_oracle() {
        let tape = Tape::new(Precision::F64);
        let tp = ThermoParams::default();
        let p = SatAdjParams::default();
        let warm_t = tape.input(280.0);
        let warm_q = tape.input(0.01);
        let warm = saturation_adjustment(
            &tape,
            warm_t,
            warm_q,
            tape.input(0.001),
            compute_qs_water(warm_t, tape.input(90000.0), &tp),
            compute_xl(warm_t, &tp),
            compute_cpm(warm_q, &tp),
            &p,
            20.0,
        );
        assert!((warm.value() - 7.130628895111177e-05).abs() < 1e-16);
        let cold_t = tape.input(260.0);
        let cold_q = tape.input(0.001);
        let water = compute_qs_water(cold_t, tape.input(100000.0), &tp);
        let xl = compute_xl(cold_t, &tp);
        let cpm = compute_cpm(cold_q, &tp);
        let evaporating = saturation_adjustment(
            &tape,
            cold_t,
            cold_q,
            tape.input(0.0001),
            water,
            xl,
            cpm,
            &p,
            20.0,
        );
        assert!((evaporating.value() + 5e-6).abs() < 1e-18);
        let clear = saturation_adjustment(
            &tape,
            cold_t,
            cold_q,
            tape.input(0.0),
            water,
            xl,
            cpm,
            &p,
            20.0,
        );
        assert_eq!(clear.value(), 0.0);
        assert_eq!(tape.jvp(&[(cold_q, 1.0)], &[clear]).unwrap()[0], 0.0);
    }

    #[test]
    fn saturated_reservoir_cap_and_local_gradient() {
        let tape = Tape::new(Precision::F64);
        let p = SatAdjParams::default();
        let t = tape.input(280.0);
        let q = tape.input(0.01);
        let rate = saturation_adjustment(
            &tape,
            t,
            q,
            tape.input(0.0),
            tape.input(0.008),
            tape.input(2.5e6),
            tape.input(1010.0),
            &p,
            20.0,
        );
        assert!(rate.value() > 0.0 && rate.value() < 0.01 / 20.0);
        let forward = tape.jvp(&[(q, 1.0)], &[rate]).unwrap()[0];
        let reverse = tape.vjp(&[(rate, 1.0)], &[q]).unwrap()[0];
        assert!(forward.is_finite() && forward > 0.0);
        assert!((forward - reverse).abs() < 1e-14);
    }
}
