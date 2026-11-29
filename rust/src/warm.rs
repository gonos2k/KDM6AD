//! Scalar warm-process rates. Rates are not state updates: autoconversion and
//! accretion each cap their own cloud mass/number departure per dt; combined
//! process departures require the coordinator's shared budget limiter. Cloud
//! and rain self-collection remove number only. Rain evaporation removes rain
//! mass and its complete-evaporation flag delegates NR -> NCCN to the caller.
//! Gates are strict as in the source; derivatives are branch-local and do not
//! certify physical conservation or differentiability at ties.
use crate::autodiff::{Precision, Tape, Var};

const FLOOR: f64 = 1.0e-9;
const EPS: f64 = 1.0e-15;

#[derive(Clone, Copy, Debug)]
pub struct AutoconvParams {
    pub qck1: f64,
    pub nraut_coeff: f64,
    pub ncmin: f64,
}
impl Default for AutoconvParams {
    fn default() -> Self {
        Self {
            qck1: 3297.941162109375,
            nraut_coeff: 3.5e9,
            ncmin: 0.01,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct AccretionParams {
    pub ncrk1: f64,
    pub ncrk2: f64,
    pub cmc: f64,
    pub g3pmc: f64,
    pub g6pmc: f64,
    pub g9pmc: f64,
    pub g1pmr: f64,
    pub g4pmr: f64,
    pub g7pmr: f64,
    pub di100: f64,
}
impl Default for AccretionParams {
    fn default() -> Self {
        Self {
            ncrk1: 3030.,
            ncrk2: 2.59e15,
            cmc: 523.5987548828125,
            g3pmc: 1.,
            g6pmc: 2.,
            g9pmc: 6.,
            g1pmr: 1.,
            g4pmr: 24.,
            g7pmr: 5040.001953125,
            di100: 1.0e-4,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct SelfCollectionParams {
    pub ncrk1: f64,
    pub ncrk2: f64,
    pub eccbrk: f64,
    pub g3pmc: f64,
    pub g6pmc: f64,
    pub g1pmr: f64,
    pub g4pmr: f64,
    pub g7pmr: f64,
    pub di100: f64,
    pub di600: f64,
    pub di2000: f64,
}
impl Default for SelfCollectionParams {
    fn default() -> Self {
        Self {
            ncrk1: 3030.,
            ncrk2: 2.59e15,
            eccbrk: 1.,
            g3pmc: 1.,
            g6pmc: 2.,
            g1pmr: 1.,
            g4pmr: 24.,
            g7pmr: 5040.001953125,
            di100: 1.0e-4,
            di600: 6.0e-4,
            di2000: 2.0e-3,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct RainEvapParams {
    pub precr1: f64,
    pub precr1_f32: f64,
    pub precr2: f64,
    pub fac_evap: f64,
}
impl Default for RainEvapParams {
    fn default() -> Self {
        Self {
            precr1: 9.801769079200154,
            precr1_f32: (((2.0_f32 * std::f32::consts::PI) * 0.78_f32) * 2.0_f32) as f64,
            precr2: 299.49725341796875,
            fac_evap: 1.,
        }
    }
}
#[derive(Clone, Copy)]
pub struct AutoconvOutputs<'g> {
    pub praut: Var<'g>,
    pub nraut: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct AccretionOutputs<'g> {
    pub pracw: Var<'g>,
    pub nracw: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct SelfCollectionOutputs<'g> {
    pub nccol: Var<'g>,
    pub nrcol: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct RainEvapOutputs<'g> {
    pub prevp: Var<'g>,
    pub rain_complete_evap: bool,
}

/// `ncmin` is the per-cell threshold, including the land/sea override.
pub fn autoconv<'g>(
    tape: &'g Tape,
    qc: Var<'g>,
    nc: Var<'g>,
    qr: Var<'g>,
    nr: Var<'g>,
    den: Var<'g>,
    qcr: Var<'g>,
    lenconcr: Var<'g>,
    p: &AutoconvParams,
    ncmin: Option<f64>,
    dt: f64,
) -> AutoconvOutputs<'g> {
    assert!(dt > 0. && dt.is_finite());
    if !(qc.value() > qcr.value() && nc.value() > ncmin.unwrap_or(p.ncmin)) {
        let z = tape.constant(0.);
        return AutoconvOutputs { praut: z, nraut: z };
    }
    let praut = (p.qck1 * qc.maxf(EPS).powf(7. / 3.) * nc.maxf(EPS).powf(-1. / 3.)).min(qc / dt);
    let raw = if qr.value() > lenconcr.value() {
        (nr / qr.maxf(EPS)) * praut
    } else {
        p.nraut_coeff * den * praut
    };
    AutoconvOutputs {
        praut,
        nraut: raw.min(nc / dt),
    }
}

pub fn accretion<'g>(
    tape: &'g Tape,
    qc: Var<'g>,
    nc: Var<'g>,
    qr: Var<'g>,
    nr: Var<'g>,
    den: Var<'g>,
    avedia_r: Var<'g>,
    rslopec3: Var<'g>,
    rslope3_r: Var<'g>,
    lenconcr: Var<'g>,
    p: &AccretionParams,
    dt: f64,
) -> AccretionOutputs<'g> {
    assert!(dt > 0. && dt.is_finite());
    if qr.value() < lenconcr.value() {
        let z = tape.constant(0.);
        return AccretionOutputs { pracw: z, nracw: z };
    }
    let cd = p.cmc / den.maxf(FLOOR);
    let g4 = p.g4pmr / p.g1pmr;
    let g7 = p.g7pmr / p.g1pmr;
    let (mass, number) = if avedia_r.value() >= p.di100 {
        (
            cd * p.ncrk1 * nc * nr * rslopec3 * (rslopec3 * p.g6pmc + rslope3_r * p.g3pmc * g4),
            p.ncrk1 * nc * nr * (rslopec3 * p.g3pmc + rslope3_r * g4),
        )
    } else {
        (
            cd * p.ncrk2
                * nc
                * nr
                * rslopec3
                * (rslopec3 * rslopec3 * p.g9pmc + rslope3_r * rslope3_r * p.g3pmc * g7),
            p.ncrk2 * nc * nr * (rslopec3 * rslopec3 * p.g6pmc + rslope3_r * rslope3_r) * g7,
        )
    };
    AccretionOutputs {
        pracw: mass.min(qc / dt),
        nracw: number.min(nc / dt),
    }
}

pub fn self_collection<'g>(
    tape: &'g Tape,
    nc: Var<'g>,
    nr: Var<'g>,
    qr: Var<'g>,
    avedia_c: Var<'g>,
    avedia_r: Var<'g>,
    rslopec3: Var<'g>,
    rslope3_r: Var<'g>,
    lenconcr: Var<'g>,
    p: &SelfCollectionParams,
) -> SelfCollectionOutputs<'g> {
    let nccol = if avedia_c.value() >= p.di100 {
        p.ncrk1 * nc * nc * rslopec3 * p.g3pmc
    } else {
        p.ncrk2 * nc * nc * rslopec3 * rslopec3 * p.g6pmc
    };
    let g4 = p.g4pmr / p.g1pmr;
    let g7 = p.g7pmr / p.g1pmr;
    let nrcol = if qr.value() < lenconcr.value() || avedia_r.value() >= p.di2000 {
        tape.constant(0.)
    } else if avedia_r.value() < p.di100 {
        p.ncrk2 * nr * nr * rslope3_r * rslope3_r * g7
    } else if avedia_r.value() < p.di600 {
        p.ncrk1 * nr * nr * rslope3_r * g4
    } else {
        (-2.5e3 * p.eccbrk * (avedia_r - p.di600)).exp() * p.ncrk1 * nr * nr * rslope3_r * g4
    };
    SelfCollectionOutputs { nccol, nrcol }
}

pub fn rain_evap<'g>(
    tape: &'g Tape,
    qr: Var<'g>,
    rh: Var<'g>,
    supsat: Var<'g>,
    n0r: Var<'g>,
    work1: Var<'g>,
    work2: Var<'g>,
    rslope: Var<'g>,
    rslopeb: Var<'g>,
    rslope2: Var<'g>,
    rslopemu: Var<'g>,
    p: &RainEvapParams,
    dt: f64,
) -> RainEvapOutputs<'g> {
    assert!(dt > 0. && dt.is_finite());
    if qr.value() <= 0. {
        return RainEvapOutputs {
            prevp: tape.constant(0.),
            rain_complete_evap: false,
        };
    }
    let prod = rslope * rslopeb;
    let (arg, precr1) = match tape.precision() {
        Precision::F32 => (prod, p.precr1_f32),
        Precision::F64 => (prod.maxf(FLOOR), p.precr1),
    };
    let coeres = rslope2 * arg.sqrt() * rslopemu;
    let bracket = precr1 * rslope2 * rslopemu + p.precr2 * work2 * coeres;
    let raw = p.fac_evap * ((rh - 1.) * n0r * bracket / work1.maxf(FLOOR));
    let cap = -qr / dt;
    let half = 0.5 * (supsat / dt);
    let evaporation = raw.value() < 0.;
    let prevp = if evaporation {
        raw.max(cap).max(half)
    } else {
        raw.min(half)
    };
    RainEvapOutputs {
        prevp,
        rain_complete_evap: evaporation && prevp.value() == cap.value(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn close(a: f64, b: f64) {
        assert!((a - b).abs() <= 2e-12 * b.abs().max(1e-20), "{a} != {b}");
    }
    #[test]
    fn reference_rates_and_branches() {
        // Independent f64 oracle values; cmc is explicitly the C++ constant.
        let t = Tape::new(Precision::F64);
        let v = |x| t.input(x);
        let a = autoconv(
            &t,
            v(0.002),
            v(1e8),
            v(1e-4),
            v(1e4),
            v(1.),
            v(1e-4),
            v(1e-5),
            &AutoconvParams::default(),
            None,
            20.,
        );
        close(a.praut.value(), 3.5807958355692636e-6);
        close(a.nraut.value(), 358.07958355692637);
        let b = accretion(
            &t,
            v(0.002),
            v(1e8),
            v(1e-4),
            v(1e4),
            v(1.),
            v(0.0002),
            v(1e-15),
            v(1e-12),
            v(1e-5),
            &AccretionParams::default(),
            20.,
        );
        close(b.pracw.value(), 3.8079274463532726e-8);
        close(b.nracw.value(), 72723.03);
        let c = self_collection(
            &t,
            v(1e8),
            v(1e4),
            v(1e-4),
            v(0.0002),
            v(0.0007),
            v(1e-15),
            v(1e-12),
            v(1e-5),
            &SelfCollectionParams::default(),
        );
        close(c.nccol.value(), 30300.000000000004);
        close(c.nrcol.value(), 5.663439294495255);
        let d = rain_evap(
            &t,
            v(1e-4),
            v(0.9),
            v(-0.001),
            v(1e7),
            v(1e8),
            v(1.),
            v(0.001),
            v(0.001),
            v(1e-6),
            v(1.),
            &RainEvapParams::default(),
            20.,
        );
        close(d.prevp.value(), -1.010126633261812e-7);
        assert!(!d.rain_complete_evap);
        let inactive = autoconv(
            &t,
            v(1e-4),
            v(1e8),
            v(0.),
            v(0.),
            v(1.),
            v(1e-4),
            v(1e-5),
            &AutoconvParams::default(),
            None,
            20.,
        );
        assert_eq!(inactive.praut.value(), 0.);
        assert_eq!(inactive.nraut.value(), 0.);
    }
}
