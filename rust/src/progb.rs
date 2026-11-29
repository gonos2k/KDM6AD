//! Scalar ProgB graupel mass/volume diagnosis. The f64 path floors volume;
//! f32 follows the C++ operational raw-division density clamp. Gamma uses a
//! differentiable Lanczos approximation evaluated in tape precision: unlike
//! the reference f32 custom kernel it does not use double intermediate GAMMLN
//! or its custom digamma VJP. Bitwise parity is therefore not established.
use crate::autodiff::{Precision, Var};

const A: [f64; 9] = [
    54.9153, 74.2262, 88.8313, 101.0411, 111.7359, 121.3625, 130.1841, 138.3714, 146.0422,
];
const B: [f64; 9] = [
    0.5446, 0.5375, 0.5339, 0.5316, 0.5299, 0.5286, 0.5275, 0.5266, 0.5258,
];
#[derive(Clone, Copy, Debug)]
pub struct ProgBParams {
    pub qcrmin: f64,
    pub dmg: f64,
    pub mug: f64,
    pub n0g: f64,
    pub g1pdgmg: f64,
    pub g1pmg: f64,
    pub rslopegmax: f64,
}
impl Default for ProgBParams {
    fn default() -> Self {
        Self {
            qcrmin: 1e-9,
            dmg: 3.,
            mug: 0.,
            n0g: 4e6,
            g1pdgmg: 6.,
            g1pmg: 1.,
            rslopegmax: 1. / 180000.,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ProgBOutputs<'g> {
    pub rhox: Var<'g>,
    pub bg: Var<'g>,
    pub cmg: Var<'g>,
    pub pidn0g: Var<'g>,
    pub avtg: Var<'g>,
    pub bvtg: Var<'g>,
    pub bvtg1: Var<'g>,
    pub bvtg2: Var<'g>,
    pub bvtg3: Var<'g>,
    pub bvtg4: Var<'g>,
    pub g1pbg: Var<'g>,
    pub g3pbg: Var<'g>,
    pub g4pbg: Var<'g>,
    pub g5pbgo2: Var<'g>,
    pub g1pdgbgmg: Var<'g>,
    pub dgbgmug1: Var<'g>,
    pub rslopegbmax: Var<'g>,
    pub pvtg: Var<'g>,
    pub precg2: Var<'g>,
}

// The Fortran six-term GAMMLN approximation expressed entirely on the graph.
fn gamma<'g>(x: Var<'g>) -> Var<'g> {
    let mut y = x;
    let mut ser = x.constant(1.000000000190015);
    for c in [
        76.18009172947146,
        -86.50532032941677,
        24.01409824083091,
        -1.231739572450155,
        0.001208650973866179,
        -0.000005395239384953,
    ] {
        y = y + 1.;
        ser = ser + c / y;
    }
    let t = x + 5.5;
    ((x + 0.5) * t.ln() - t + (2.5066282746310005 * ser / x).ln()).exp()
}
/// Diagnose one scalar cell. `bg` is the volume mixing ratio; the returned
/// `bg` is mass divided by clamped density for active cells and is unchanged
/// when inactive. A selected interpolation segment determines the derivative.
pub fn progb_param<'g>(qg: Var<'g>, bg: Var<'g>, p: ProgBParams) -> ProgBOutputs<'g> {
    let z = qg.constant(0.);
    let active =
        qg.value() > qg.constant(p.qcrmin).value() || bg.value() > bg.constant(1e-15).value();
    if !active {
        return ProgBOutputs {
            rhox: qg.constant(400.),
            bg,
            cmg: z,
            pidn0g: z,
            avtg: z,
            bvtg: z,
            bvtg1: z,
            bvtg2: z,
            bvtg3: z,
            bvtg4: z,
            g1pbg: z,
            g3pbg: z,
            g4pbg: z,
            g5pbgo2: z,
            g1pdgbgmg: z,
            dgbgmug1: z,
            rslopegbmax: z,
            pvtg: z,
            precg2: z,
        };
    }
    let den = if qg.precision() == Precision::F32 {
        bg
    } else {
        bg.clamp(1e-15, f64::INFINITY)
    };
    let raw = qg / den;
    let rhox = if qg.precision() == Precision::F32 && raw.value().is_nan() {
        qg.constant(100.)
    } else {
        raw.clamp(100., 900.)
    };
    let bg = qg / rhox;
    let cmg = std::f64::consts::PI * rhox / 6.;
    let pidn0g = cmg * p.n0g * p.g1pdgmg / p.g1pmg;
    let idx = (((rhox.value() / 100.).floor() as usize).saturating_sub(1)).min(7);
    let (avtg, bvtg) = if rhox.value() == 900. {
        (qg.constant(A[8]), qg.constant(B[8]))
    } else {
        let d = rhox - qg.constant((idx + 1) as f64 * 100.);
        let inv = qg.constant(1.) / qg.constant(100.);
        (
            qg.constant(A[idx]) + d * (qg.constant(A[idx + 1]) - qg.constant(A[idx])) * inv,
            qg.constant(B[idx]) + d * (qg.constant(B[idx + 1]) - qg.constant(B[idx])) * inv,
        )
    };
    let bvtg1 = 1. + bvtg;
    let bvtg2 = 2.5 + 0.5 * bvtg + p.mug;
    let bvtg3 = 3. + bvtg + p.mug;
    let bvtg4 = 4. + bvtg;
    let dgbgmug1 = 1. + p.dmg + bvtg + p.mug;
    let g1pbg = gamma(bvtg1.clamp(1e-15, f64::INFINITY));
    let g3pbg = gamma(bvtg3.clamp(1e-15, f64::INFINITY));
    let g4pbg = gamma(bvtg4.clamp(1e-15, f64::INFINITY));
    let g5pbgo2 = gamma(bvtg2.clamp(1e-15, f64::INFINITY));
    let g1pdgbgmg = gamma(dgbgmug1.clamp(1e-15, f64::INFINITY));
    let rslopegbmax = qg.constant(p.rslopegmax).pow(bvtg);
    let pvtg = avtg * g1pdgbgmg / p.g1pdgmg;
    let precg2 = 1.24 * avtg.clamp(1e-15, f64::INFINITY).powf(0.5) * g5pbgo2;
    ProgBOutputs {
        rhox,
        bg,
        cmg,
        pidn0g,
        avtg,
        bvtg,
        bvtg1,
        bvtg2,
        bvtg3,
        bvtg4,
        g1pbg,
        g3pbg,
        g4pbg,
        g5pbgo2,
        g1pdgbgmg,
        dgbgmug1,
        rslopegbmax,
        pvtg,
        precg2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Tape;
    #[test]
    fn oracle_fixture_and_branches() {
        for precision in [Precision::F64, Precision::F32] {
            let tape = Tape::new(precision);
            let q = tape.input(0.001);
            let b = tape.input(0.001 / 450.);
            let x = progb_param(q, b, ProgBParams::default());
            assert!((x.rhox.value() - 450.).abs() < 0.0001);
            assert!((x.avtg.value() - 106.3885).abs() < 0.0001);
            assert!((x.bvtg.value() - 0.53075).abs() < 1e-6);
            assert!((x.g1pbg.value() - 0.8876105707548152).abs() < 2e-5);
            assert!((x.precg2.value() - 20.832556906683834).abs() < 0.001);
            let inactive =
                progb_param(tape.constant(0.), tape.constant(0.), ProgBParams::default());
            assert_eq!(inactive.rhox.value(), 400.);
            assert_eq!(inactive.bg.value(), 0.);
            assert_eq!(inactive.precg2.value(), 0.);
            let upper = progb_param(q, tape.constant(1e-8), ProgBParams::default());
            assert_eq!(upper.rhox.value(), 900.);
        }
    }
    #[test]
    fn f64_jvp_vjp_and_independent_difference() {
        let tape = Tape::new(Precision::F64);
        let q = tape.input(0.001);
        let b = tape.constant(0.001 / 450.);
        let o = progb_param(q, b, ProgBParams::default());
        let j = tape.jvp(&[(q, 1.)], &[o.precg2]).unwrap()[0];
        let v = tape.vjp(&[(o.precg2, 1.)], &[q]).unwrap()[0];
        assert!((j - v).abs() < 1e-8);
        let h = 1e-8;
        let plus = progb_param(tape.constant(0.001 + h), b, ProgBParams::default())
            .precg2
            .value();
        let minus = progb_param(tape.constant(0.001 - h), b, ProgBParams::default())
            .precg2
            .value();
        assert!(((plus - minus) / (2. * h) - j).abs() < j.abs() * 1e-7);
    }
}
