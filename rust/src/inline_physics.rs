//! Inline coordinator updates for D1–D4 and homogeneous cloud freezing.
//! Melt rates `psmlt`/`pgmlt` and `delta_brs_melt` are per second; ice melt
//! and the freezing terms are step amounts. Inputs are already applied/capped
//! process values: these functions neither diagnose rates nor enforce a combined
//! budget. Mass/number transfer and heat updates follow coordinator source order.
use crate::autodiff::Var;
use crate::coord_types::Layer;
use crate::thermo::{compute_cpm, compute_xl, ThermoParams};

#[derive(Clone, Copy, Debug)]
pub struct InlineMeltFreeze<'g> {
    pub psmlt: Var<'g>,
    pub pgmlt: Var<'g>,
    pub pimlt_qi: Var<'g>,
    pub pimlt_ni: Var<'g>,
    pub sfac_melt: Var<'g>,
    pub gfac_melt: Var<'g>,
    pub delta_brs_melt: Var<'g>,
    pub pinuc: Var<'g>,
    pub ninuc: Var<'g>,
    pub pfrzdtc: Var<'g>,
    pub nfrzdtc: Var<'g>,
    pub pfrzdtr: Var<'g>,
    pub nfrzdtr: Var<'g>,
    pub delta_brs_freeze: Var<'g>,
}

/// Apply D1–D4 to a working state, without final state clamping. `supcol`,
/// `cpm` and `xl` are the entry preamble values and `xls` is sublimation
/// latent heat. The graupel volume `brs` is represented by `Layer::bg`.
pub fn apply_melt_freeze_inline<'g>(
    state: Layer<'g>,
    mf: InlineMeltFreeze<'g>,
    supcol: Var<'g>,
    cpm: Var<'g>,
    xl: Var<'g>,
    dtcld: f64,
    xls: f64,
) -> Layer<'g> {
    assert!(dtcld.is_finite() && dtcld > 0.);
    let warm_mask = supcol.constant(if supcol.value() < 0. { 1. } else { 0. });
    let cpm_safe = cpm.clamp(1e-9, f64::INFINITY);
    let freeze_coeff = (xls - xl) / cpm_safe;
    let qc1 = state.qc - mf.pinuc + mf.pimlt_qi;
    let qi1 = state.qi + mf.pinuc - mf.pimlt_qi;
    let nc1 = state.nc - mf.ninuc + mf.pimlt_ni;
    let ni1 = state.ni + mf.ninuc - mf.pimlt_ni;
    let t_d1 =
        state.t + (dtcld * 350000.) / cpm_safe * mf.psmlt + (dtcld * 350000.) / cpm_safe * mf.pgmlt
            - 350000. / cpm_safe * mf.pimlt_qi;
    let t_d2 = t_d1 + freeze_coeff * mf.pinuc;
    let t_d3 = t_d2 + freeze_coeff * mf.pfrzdtc;
    Layer {
        qc: qc1 - mf.pfrzdtc,
        qr: state.qr - dtcld * mf.psmlt * warm_mask - dtcld * mf.pgmlt * warm_mask - mf.pfrzdtr,
        qs: state.qs + dtcld * mf.psmlt,
        qg: state.qg + dtcld * mf.pgmlt + mf.pfrzdtr,
        qi: qi1 + mf.pfrzdtc,
        nc: nc1 - mf.nfrzdtc,
        nr: state.nr + (-mf.nfrzdtr) + dtcld * (-mf.sfac_melt * mf.psmlt - mf.gfac_melt * mf.pgmlt),
        ni: ni1 + mf.nfrzdtc,
        bg: state.bg + (dtcld * mf.delta_brs_melt + mf.delta_brs_freeze),
        t: t_d3 + freeze_coeff * mf.pfrzdtr,
        ..state
    }
}

/// Freeze all cloud water and cloud number when supercooling and qc pass the
/// strict gates. Thermodynamic coefficients are diagnosed at the entry state.
pub fn apply_homogeneous_freeze_supercold<'g>(
    state: Layer<'g>,
    thermo: &ThermoParams,
    supcol_threshold: f64,
) -> Layer<'g> {
    let supcol = thermo.t0c - state.t;
    let mask = state.t.constant(
        if supcol.value() > supcol.constant(supcol_threshold).value() && state.qc.value() > 0. {
            1.
        } else {
            0.
        },
    );
    let inv = 1. - mask;
    let xl = compute_xl(state.t, thermo);
    let cpm = compute_cpm(state.qv, thermo).clamp(1e-9, f64::INFINITY);
    let dt = (thermo.xls - xl) / cpm * state.qc;
    Layer {
        qc: state.qc * inv,
        qi: state.qi + state.qc * mask,
        nc: state.nc * inv,
        ni: state.ni + state.nc * mask,
        t: state.t + dt * mask,
        ..state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::{Precision, Tape};
    fn layer(t: &Tape) -> Layer<'_> {
        let c = |x| t.constant(x);
        Layer {
            t: c(250.),
            qv: c(0.001),
            qc: c(0.004),
            qr: c(0.003),
            qi: c(0.002),
            qs: c(0.005),
            qg: c(0.006),
            nccn: c(12.),
            nc: c(40.),
            ni: c(20.),
            nr: c(30.),
            bg: c(1e-5),
        }
    }
    #[test]
    fn inline_transfers_and_heat() {
        for precision in [Precision::F64, Precision::F32] {
            let tape = Tape::new(precision);
            let c = |x| tape.constant(x);
            let s = layer(&tape);
            let p = tape.input(0.0001);
            let mf = InlineMeltFreeze {
                psmlt: c(-0.00001),
                pgmlt: c(-0.00002),
                pimlt_qi: c(0.0003),
                pimlt_ni: c(2.),
                sfac_melt: c(3.),
                gfac_melt: c(4.),
                delta_brs_melt: c(-1e-8),
                pinuc: p,
                ninuc: c(1.),
                pfrzdtc: c(0.0002),
                nfrzdtc: c(3.),
                pfrzdtr: c(0.0004),
                nfrzdtr: c(4.),
                delta_brs_freeze: c(4e-7),
            };
            let out = apply_melt_freeze_inline(s, mf, c(-1.), c(1000.), c(2.5e6), 10., 2.85e6);
            let before = s.qc.value() + s.qr.value() + s.qi.value() + s.qs.value() + s.qg.value();
            let after =
                out.qc.value() + out.qr.value() + out.qi.value() + out.qs.value() + out.qg.value();
            assert!((before - after).abs() < 2e-9);
            assert!((out.bg.value() - (s.bg.value() - 1e-7 + 4e-7)).abs() < 2e-12);
            assert!(
                (out.t.value() - (250. - 0.035 - 0.07 - 0.105 + 0.035 + 0.07 + 0.14)).abs()
                    < 0.0001
            );
            let j = tape.jvp(&[(p, 1.)], &[out.qc, out.qi, out.t]).unwrap();
            assert!(
                (j[0] + 1.).abs() < 1e-6 && (j[1] - 1.).abs() < 1e-6 && (j[2] - 350.).abs() < 1e-5
            );
        }
    }
    #[test]
    fn homogeneous_gate_and_transfer() {
        let tape = Tape::new(Precision::F64);
        let mut s = layer(&tape);
        s.t = tape.input(220.);
        s.qc = tape.input(0.004);
        let out = apply_homogeneous_freeze_supercold(s, &ThermoParams::default(), 40.);
        assert_eq!(out.qc.value(), 0.);
        assert_eq!(out.nc.value(), 0.);
        assert_eq!(out.ni.value(), 60.);
        assert!((out.qi.value() - 0.006).abs() < 1e-15);
        assert!(out.t.value() > s.t.value());
        let j = tape.jvp(&[(s.qc, 1.)], &[out.qc, out.qi]).unwrap();
        assert_eq!(j, vec![0., 1.]);
        let threshold = Layer {
            t: tape.constant(233.15),
            ..s
        };
        let out = apply_homogeneous_freeze_supercold(threshold, &ThermoParams::default(), 40.);
        assert_eq!(out.qc.value(), threshold.qc.value());
    }
}
