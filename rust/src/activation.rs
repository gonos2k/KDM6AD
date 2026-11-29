//! Post-microphysics CCN activation and saturation adjustment for one cell.
//!
//! This ports the `nccn`-supplied path of Python
//! `coordinator.apply_satadj_step_torch`. The caller supplies the latent heat
//! and heat capacity staged by the coordinator, and owns all other KDM state.
//! Number concentrations use the source's raw volume-number convention.
//! The final reservoir clamp may add or remove number. The ledger fields record
//! the applied changes at tape precision rather than assuming conservation.

use crate::autodiff::{Tape, Var};
use crate::satadj::{saturation_adjustment, SatAdjParams};
use crate::thermo::{compute_qs_water, ThermoParams};

const QCRMIN: f64 = 1.0e-9;
const EPS: f64 = 1.0e-15;
const NCCN_MIN: f64 = 1.0e8;
const NCCN_MAX: f64 = 2.0e10;
// 4*pi*DENR*(ACTR*1e-6)^3, initialized with the source's binary32
// multiplication order before widening into either precision path.
const PCACT_MASS: f64 = 4.2411505487031584e-14;

#[derive(Clone, Copy, Debug)]
pub struct ActivationInput<'g> {
    /// Temperature in K.
    pub t: Var<'g>,
    /// Water vapor and cloud-water mixing ratios in kg/kg.
    pub qv: Var<'g>,
    pub qc: Var<'g>,
    /// Raw droplet and CCN number concentrations per unit volume.
    pub nc: Var<'g>,
    pub nccn: Var<'g>,
    pub pressure: Var<'g>,
    pub density: Var<'g>,
    /// Coordinator-staged latent heat and moist heat capacity.
    pub xl: Var<'g>,
    pub cpm: Var<'g>,
}

#[derive(Clone, Copy, Debug)]
pub struct ActivationOutput<'g> {
    pub t: Var<'g>,
    pub qv: Var<'g>,
    pub qc: Var<'g>,
    pub nc: Var<'g>,
    pub nccn: Var<'g>,
    /// CCN activation rates, and condensation/evaporation rate.
    pub pcact: Var<'g>,
    pub ncact: Var<'g>,
    pub pcond: Var<'g>,
    /// Cloud number transferred to the CCN pool by the equality gate.
    pub nc_evap: Var<'g>,
    pub complete_evap: bool,
    /// Signed vapor plus cloud mass and cloud plus CCN number changes.
    pub water_delta: Var<'g>,
    pub number_delta: Var<'g>,
}

/// Saturation-only result for callers that do not supply a CCN reservoir.
#[derive(Clone, Copy, Debug)]
pub struct SaturationOnlyOutput<'g> {
    pub t: Var<'g>,
    pub qv: Var<'g>,
    pub qc: Var<'g>,
    pub pcond: Var<'g>,
    pub water_delta: Var<'g>,
}

/// Legacy component-only path for an omitted CCN reservoir. The caller keeps
/// all number fields unchanged. This follows the oracle's `nccn=None` branch.
pub fn apply_satadj_without_ccn<'g>(
    tape: &'g Tape,
    input: ActivationInput<'g>,
    thermo: &ThermoParams,
    satadj: &SatAdjParams,
    dtcld: f64,
) -> SaturationOnlyOutput<'g> {
    let cpm_safe = input.cpm.clamp(QCRMIN, f64::INFINITY);
    let qs1 = compute_qs_water(input.t, input.pressure, thermo);
    let pcond = saturation_adjustment(
        tape, input.t, input.qv, input.qc, qs1, input.xl, cpm_safe, satadj, dtcld,
    );
    let qv = (input.qv - pcond * dtcld).clamp(0.0, f64::INFINITY);
    let qc = (input.qc + pcond * dtcld).clamp(0.0, f64::INFINITY);
    let t = input.t + pcond * input.xl / cpm_safe * dtcld;
    SaturationOnlyOutput {
        t,
        qv,
        qc,
        pcond,
        water_delta: (qv - input.qv) + (qc - input.qc),
    }
}

/// Apply CCN activation, saturation adjustment and number-return in source order.
///
/// `dtcld` is a finite positive timestep in seconds. The activation and
/// complete-evaporation conditions use the values at the active tape precision.
/// `xl` and `cpm` remain the supplied, staged values through both updates.
/// Branch derivatives are local to the executed conditions.
pub fn apply_satadj_step<'g>(
    tape: &'g Tape,
    input: ActivationInput<'g>,
    thermo: &ThermoParams,
    satadj: &SatAdjParams,
    dtcld: f64,
) -> ActivationOutput<'g> {
    assert!(
        dtcld.is_finite() && dtcld > 0.0,
        "dtcld must be positive and finite"
    );
    let cpm_safe = input.cpm.clamp(QCRMIN, f64::INFINITY);
    let qs1 = compute_qs_water(input.t, input.pressure, thermo);
    let sw_percent = (input.qv / qs1.clamp(QCRMIN, f64::INFINITY) - 1.0) * 100.0;
    let sw_ratio = (sw_percent / 0.48).clamp(0.0, f64::INFINITY);
    let fraction = sw_ratio.clamp(EPS, f64::INFINITY).powf(0.6).minf(1.0);
    let raw_ncact =
        ((input.nccn + input.nc) * fraction - input.nc).clamp(0.0, f64::INFINITY) / dtcld;
    let capped_ncact = raw_ncact.min(input.nccn.clamp(0.0, f64::INFINITY) / dtcld);
    let ncact = if sw_percent.value() > 0.0 {
        capped_ncact
    } else {
        tape.constant(0.0)
    };
    let pcact = (PCACT_MASS * ncact / (3.0 * input.density))
        .min(input.qv.clamp(0.0, f64::INFINITY) / dtcld);

    let qv_pre = (input.qv - pcact * dtcld).clamp(0.0, f64::INFINITY);
    let qc_pre = (input.qc + pcact * dtcld).clamp(0.0, f64::INFINITY);
    let t_pre = input.t + pcact * input.xl / cpm_safe * dtcld;
    let nc_pre = (input.nc + ncact * dtcld).clamp(0.0, f64::INFINITY);
    let nccn_pre = (input.nccn - ncact * dtcld).clamp(0.0, f64::INFINITY);

    let qs_pre = compute_qs_water(t_pre, input.pressure, thermo);
    let pcond = saturation_adjustment(
        tape, t_pre, qv_pre, qc_pre, qs_pre, input.xl, cpm_safe, satadj, dtcld,
    );
    // The legacy gate is bare equality, including pcond == -0 when qc is 0.
    let complete_evap = pcond.value() == (-qc_pre / dtcld).value();
    let nc_evap = if complete_evap {
        nc_pre
    } else {
        tape.constant(0.0)
    };
    let nc = (nc_pre - nc_evap).clamp(0.0, f64::INFINITY);
    let nccn = (nccn_pre + nc_evap).clamp(NCCN_MIN, NCCN_MAX);
    let qv = (qv_pre - pcond * dtcld).clamp(0.0, f64::INFINITY);
    let qc = (qc_pre + pcond * dtcld).clamp(0.0, f64::INFINITY);
    let t = t_pre + pcond * input.xl / cpm_safe * dtcld;
    let water_delta = (qv - input.qv) + (qc - input.qc);
    let number_delta = (nc - input.nc) + (nccn - input.nccn);
    ActivationOutput {
        t,
        qv,
        qc,
        nc,
        nccn,
        pcact,
        ncact,
        pcond,
        nc_evap,
        complete_evap,
        water_delta,
        number_delta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::{Precision, Tape};

    fn input<'g>(tape: &'g Tape, qv: f64, qc: f64, nccn: f64) -> ActivationInput<'g> {
        ActivationInput {
            t: tape.input(280.0),
            qv: tape.input(qv),
            qc: tape.input(qc),
            nc: tape.input(1.0e7),
            nccn: tape.input(nccn),
            pressure: tape.input(90000.0),
            density: tape.input(1.1),
            xl: tape.input(2.5e6),
            cpm: tape.input(1010.0),
        }
    }

    fn apply<'g>(tape: &'g Tape, x: ActivationInput<'g>) -> ActivationOutput<'g> {
        apply_satadj_step(
            tape,
            x,
            &ThermoParams::default(),
            &SatAdjParams::default(),
            20.0,
        )
    }

    #[test]
    fn supersaturation_matches_oracle_and_records_number_clamp() {
        let tape = Tape::new(Precision::F64);
        let output = apply(&tape, input(&tape, 0.008, 0.0002, 2e8));
        for (actual, expected, tol) in [
            (output.t.value(), 281.23130783783154, 1e-12),
            (output.qv.value(), 0.007502551633516051, 1e-16),
            (output.qc.value(), 0.0006974483664839485, 1e-16),
            (output.nc.value(), 210000000.0, 1e-7),
            (output.nccn.value(), 100000000.0, 1e-7),
        ] {
            assert!((actual - expected).abs() < tol, "{actual} vs {expected}");
        }
        assert!(output.pcact.value() > 0.0 && output.ncact.value() > 0.0);
        assert!(!output.complete_evap);
        assert!(output.water_delta.value().abs() < 1e-17);
        assert_eq!(output.number_delta.value(), 1e8);
    }

    #[test]
    fn complete_evaporation_and_zero_cloud_return_number() {
        for (qc, expected_t, expected_qv) in
            [(0.0001, 279.7524752475247, 0.0061), (0.0, 280.0, 0.006)]
        {
            let tape = Tape::new(Precision::F64);
            let output = apply(&tape, input(&tape, 0.006, qc, 2e8));
            assert!(output.complete_evap);
            assert_eq!(output.nc.value(), 0.0);
            assert_eq!(output.nccn.value(), 2.1e8);
            assert_eq!(output.nc_evap.value(), 1e7);
            assert_eq!(output.qc.value(), 0.0);
            assert!((output.t.value() - expected_t).abs() < 1e-12);
            assert!((output.qv.value() - expected_qv).abs() < 1e-16);
            assert!(output.water_delta.value().abs() < 1e-17);
        }
    }

    #[test]
    fn omitted_ccn_matches_saturation_only_component() {
        let tape = Tape::new(Precision::F64);
        let values = input(&tape, 0.008, 0.0002, 2e8);
        let output = apply_satadj_without_ccn(
            &tape,
            values,
            &ThermoParams::default(),
            &SatAdjParams::default(),
            20.0,
        );
        assert!((output.t.value() - 281.23158742136883).abs() < 1e-12);
        assert!((output.qv.value() - 0.007502438681766986).abs() < 1e-16);
        assert!((output.qc.value() - 0.0006975613182330143).abs() < 1e-16);
        assert!(output.water_delta.value().abs() < 1e-17);
    }

    #[test]
    fn reads_raw_ccn_before_final_clamp() {
        let tape = Tape::new(Precision::F64);
        let above = apply(&tape, input(&tape, 0.01, 0.0002, 2.2e10));
        let at = apply(&tape, input(&tape, 0.01, 0.0002, 2.0e10));
        assert!(above.ncact.value() > at.ncact.value());
        assert!((above.nc.value() - 22010000000.0).abs() < 1e-4);
        assert!((above.t.value() - 283.42439639971275).abs() < 1e-12);
    }

    #[test]
    fn f32_active_evaporation_and_raw_ccn_match_oracle_bits() {
        let expected = [
            (
                0.008,
                0.0002,
                2e8,
                [0x438c9d9b, 0x3bf5d7ec, 0x3a36d554, 0x4d484588, 0x4cbebc20],
            ),
            (
                0.006,
                0.0001,
                2e8,
                [0x438be051, 0x3bc7e282, 0, 0, 0x4d484588],
            ),
            (0.006, 0.0, 2e8, [0x438c0000, 0x3bc49ba6, 0, 0, 0x4d484588]),
            (
                0.01,
                0.0002,
                2.2e10,
                [0x438db652, 0x3c0d2c6a, 0x3acf8be8, 0x50a3fcbf, 0x4cbebc20],
            ),
        ];
        for (qv, qc, nccn, bits) in expected {
            let tape = Tape::new(Precision::F32);
            let output = apply(&tape, input(&tape, qv, qc, nccn));
            let actual = [output.t, output.qv, output.qc, output.nc, output.nccn]
                .map(|v| (v.value() as f32).to_bits());
            assert_eq!(actual, bits);
        }
    }

    #[test]
    fn active_branch_jvp_vjp_and_finite_difference() {
        let tape = Tape::new(Precision::F64);
        let x = input(&tape, 0.008, 0.0002, 2e8);
        let result = apply(&tape, x);
        let jvp = tape.jvp(&[(x.qv, 1.0)], &[result.t]).unwrap()[0];
        let vjp = tape.vjp(&[(result.t, 1.0)], &[x.qv]).unwrap()[0];
        let h = 1e-7;
        let evaluate = |qv: f64| {
            let temporary = Tape::new(Precision::F64);
            apply(&temporary, input(&temporary, qv, 0.0002, 2e8))
                .t
                .value()
        };
        let fd = (evaluate(0.008 + h) - evaluate(0.008 - h)) / (2.0 * h);
        assert!((jvp - vjp).abs() < 1e-10);
        assert!((jvp - fd).abs() / jvp.abs().max(1.0) < 1e-7);
    }
}
