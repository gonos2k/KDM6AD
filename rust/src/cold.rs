//! Scalar C3–C6 cold-process rates, following `oracle/kdm6/cold.py`.
//! These are rates, not applied updates. Deposition transfers vapor to the
//! corresponding hydrometeor for positive rates and reverses for negative;
//! aggregation transfers ice mass to snow and removes ice number; evaporation
//! removes snow/graupel mass. Number conventions follow the oracle: nucleation
//! and aggregation number rates are per volume, while mass rates are kg/kg/s.
//! The caller must apply shared budgets and complete-sublimation number changes.
//! Branch derivatives are local, and equality boundaries are not smooth.
use crate::autodiff::{Tape, Var};

const FLOOR: f64 = 1e-9;

#[derive(Clone, Copy)]
pub struct Nucleation<'g> {
    pub pinud: Var<'g>,
    pub ninud: Var<'g>,
    pub ifsat: bool,
}

/// Cooper nucleation; `ni` is number per volume, `den` is air density.
pub fn ice_nucleation<'g>(
    tape: &'g Tape,
    supcol: Var<'g>,
    supsat: Var<'g>,
    rh_ice: Var<'g>,
    prevp: Var<'g>,
    ni: Var<'g>,
    den: Var<'g>,
    dt: f64,
) -> Nucleation<'g> {
    assert!(dt.is_finite() && dt > 0.);
    // The host initializes the seed mass in REAL(4), even for the f64 map.
    let r = 10e-6_f32;
    let mass = ((((4f32 / 3.) * std::f32::consts::PI) * 500.) * ((r * r) * r)) as f64;
    let satdt = supsat / dt;
    let outer = (supcol.value() > 8. && supsat.value() > 0.)
        || rh_ice.value() > tape.constant(1.08).value();
    let nid = (0.005 * (0.304 * supcol).exp() * 1000.)
        .maxf(0.)
        .minf(500000.);
    let z = tape.constant(0.);
    let (pinud, ninud) = if outer && nid.value() > ni.value() {
        let density = den.maxf(FLOOR);
        let raw = ((nid - ni) / dt) / density * mass;
        let p = raw.min(0.5 * satdt).min(satdt - prevp);
        (p, p * density / mass)
    } else {
        (z, z)
    };
    Nucleation {
        pinud,
        ninud,
        ifsat: outer && (prevp + pinud).value().abs() >= satdt.value().abs(),
    }
}

#[derive(Clone, Copy)]
pub struct Slope<'g> {
    pub slope: Var<'g>,
    pub slope2: Var<'g>,
    pub slopeb: Var<'g>,
    pub slopemu: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct DepSubParams {
    pub g2pmi: f64,
    pub precs1: f64,
    pub precs2: f64,
    pub precg1: f64,
    pub qcrmin: f64,
}
#[derive(Clone, Copy)]
pub struct DepSubInputs<'g> {
    pub qi: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub rh_ice: Var<'g>,
    pub supcol: Var<'g>,
    pub supsat: Var<'g>,
    pub prevp: Var<'g>,
    pub pinud: Var<'g>,
    pub ifsat: bool,
    pub n0i: Var<'g>,
    pub n0so: Var<'g>,
    pub n0go: Var<'g>,
    pub n0sfac: Var<'g>,
    pub work1: Var<'g>,
    pub work2: Var<'g>,
    pub precg2: Var<'g>,
    pub ice: Slope<'g>,
    pub snow: Slope<'g>,
    pub graupel: Slope<'g>,
}
#[derive(Clone, Copy)]
pub struct DepSub<'g> {
    pub pidep: Var<'g>,
    pub psdep: Var<'g>,
    pub pgdep: Var<'g>,
    pub ifsat: bool,
    pub ice_complete_sublim: bool,
}
fn cap<'g>(raw: Var<'g>, mass: Var<'g>, half: Var<'g>, available: Var<'g>, dt: f64) -> Var<'g> {
    if raw.value() < 0. {
        raw.max(-mass / dt).max(half).max(available)
    } else {
        raw.min(half).min(available)
    }
}
fn coeres<'g>(s: Slope<'g>, floor: f64) -> Var<'g> {
    s.slope2 * (s.slope * s.slopeb).maxf(floor).sqrt() * s.slopemu
}
fn saturated<'g>(sum: Var<'g>, satdt: Var<'g>) -> bool {
    sum.value().abs() >= satdt.value().abs()
}

/// Sequential ice, snow, graupel deposition with the source's cumulative gates.
pub fn dep_sub<'g>(tape: &'g Tape, x: DepSubInputs<'g>, p: DepSubParams, dt: f64) -> DepSub<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    let sat = x.supsat / dt;
    let half = 0.5 * sat;
    let w = x.work1.maxf(p.qcrmin);
    let cold = x.supcol.value() > 0.;
    let mut flag = x.ifsat;
    let mut complete = false;
    let pi = if cold && x.qi.value() > 0. && !flag {
        let raw = 4. * x.n0i * p.g2pmi * x.ice.slopemu * x.ice.slope2 * (x.rh_ice - 1.) / w;
        complete = raw.value() == (-x.qi / dt).value() && raw.value() < 0.;
        let v = cap(raw, x.qi, half, sat - x.prevp - x.pinud, dt);
        flag |= saturated(x.prevp + x.pinud + v, sat);
        v
    } else {
        z
    };
    let ps = if cold && x.qs.value() > 0. && !flag {
        let raw = (x.rh_ice - 1.)
            * x.n0sfac
            * (p.precs1 * x.n0so * x.snow.slope2 * x.snow.slopemu
                + p.precs2 * x.n0so * x.work2 * coeres(x.snow, p.qcrmin))
            / w;
        let v = cap(raw, x.qs, half, sat - x.prevp - x.pinud - pi, dt);
        flag |= saturated(x.prevp + x.pinud + pi + v, sat);
        v
    } else {
        z
    };
    let pg = if cold && x.qg.value() > 0. && !flag {
        let raw = (x.rh_ice - 1.)
            * (p.precg1 * x.n0go * x.graupel.slope2 * x.graupel.slopemu
                + x.precg2 * x.n0go * x.work2 * coeres(x.graupel, p.qcrmin))
            / w;
        let v = cap(raw, x.qg, half, sat - x.prevp - x.pinud - pi - ps, dt);
        flag |= saturated(x.prevp + x.pinud + pi + ps + v, sat);
        v
    } else {
        z
    };
    DepSub {
        pidep: pi,
        psdep: ps,
        pgdep: pg,
        ifsat: flag,
        ice_complete_sublim: complete,
    }
}

/// Ice to snow mass rate and ice number departure (per volume per second).
pub fn ice_aggregation<'g>(
    tape: &'g Tape,
    qi: Var<'g>,
    ni: Var<'g>,
    t: Var<'g>,
    den: Var<'g>,
    supcol: Var<'g>,
    dt: f64,
) -> (Var<'g>, Var<'g>) {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    if !(supcol.value() > 0. && qi.value() > 0. && ni.value() > 0.) {
        return (z, z);
    }
    let n = -supcol;
    let (a, exponent) = if t.value() > tape.constant(255.66).value() {
        (0.4632, -6. - 0.0413 * n)
    } else {
        (0.2316, -4. + 0.0519 * n)
    };
    let qi0 = a * tape.constant(10.).pow(exponent) * den;
    let mass = (0.005 * (0.025 * n).exp() * (qi - qi0))
        .maxf(0.)
        .min(qi / dt);
    let d = 1.25e-4_f32;
    let miaut = (((std::f32::consts::PI * 500.) * ((d * d) * d)) / 6.) as f64;
    (mass, (mass * den / miaut).min(ni / dt))
}

/// Shared inputs for warm snow/graupel evaporation; `factor` is n0sfac for
/// snow and one for graupel. `coeff2` is the runtime graupel coefficient.
pub fn evaporation<'g>(
    tape: &'g Tape,
    mass: Var<'g>,
    rh_water: Var<'g>,
    supcol: Var<'g>,
    n0: Var<'g>,
    factor: Var<'g>,
    work1: Var<'g>,
    work2: Var<'g>,
    slope: Slope<'g>,
    coeff1: f64,
    coeff2: Var<'g>,
    qcrmin: f64,
    dt: f64,
) -> Var<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    if !(supcol.value() < 0. && mass.value() > 0. && rh_water.value() < 1.) {
        return z;
    }
    let raw = (rh_water - 1.)
        * factor
        * (coeff1 * n0 * slope.slope2 * slope.slopemu
            + coeff2 * n0 * work2 * coeres(slope, qcrmin))
        / work1.maxf(qcrmin);
    raw.max(-mass / dt).min(z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Precision;
    #[test]
    fn active_evaporation_value_and_direction() {
        for precision in [Precision::F32, Precision::F64] {
            let tape = Tape::new(precision);
            let c = |v| tape.constant(v);
            let rh = tape.input(0.8);
            let s = Slope {
                slope: c(1.),
                slope2: c(1.),
                slopeb: c(1.),
                slopemu: c(1.),
            };
            let out = evaporation(
                &tape,
                c(10.),
                rh,
                c(-1.),
                c(1.),
                c(1.),
                c(1.),
                c(1.),
                s,
                2.,
                c(3.),
                1e-9,
                1.,
            );
            assert!((out.value() + 1.).abs() < 1e-6);
            let j = tape.jvp(&[(rh, 1.)], &[out]).unwrap()[0];
            let v = tape.vjp(&[(out, 1.)], &[rh]).unwrap()[0];
            assert!((j - 5.).abs() < 1e-6 && (v - 5.).abs() < 1e-6);
            assert_eq!(
                evaporation(
                    &tape,
                    c(10.),
                    rh,
                    c(1.),
                    c(1.),
                    c(1.),
                    c(1.),
                    c(1.),
                    s,
                    2.,
                    c(3.),
                    1e-9,
                    1.
                )
                .value(),
                0.
            );
        }
    }
    #[test]
    fn active_nucleation_and_aggregation() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let ni = tape.input(0.);
        let n = ice_nucleation(&tape, c(10.), c(0.1), c(1.1), c(0.), ni, c(1.), 1.);
        assert!(n.pinud.value() > 0. && n.ninud.value() > 0.);
        assert!((tape.jvp(&[(ni, 1.)], &[n.ninud]).unwrap()[0] + 1.).abs() < 1e-12);
        let qi = tape.input(0.001);
        let (mass, number) = ice_aggregation(&tape, qi, c(1e9), c(260.), c(1.), c(10.), 1.);
        assert!(mass.value() > 0. && number.value() > 0.);
        let tangent = tape.jvp(&[(qi, 1.)], &[mass]).unwrap()[0];
        assert!((tangent - 0.005 * (-0.25f64).exp()).abs() < 1e-14);
    }
    #[test]
    fn deposition_and_saturation_gate() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let rh = tape.input(1.1);
        let s = Slope {
            slope: c(1.),
            slope2: c(1.),
            slopeb: c(1.),
            slopemu: c(1.),
        };
        let x = DepSubInputs {
            qi: c(1.),
            qs: c(0.),
            qg: c(0.),
            rh_ice: rh,
            supcol: c(1.),
            supsat: c(10.),
            prevp: c(0.),
            pinud: c(0.),
            ifsat: false,
            n0i: c(1.),
            n0so: c(1.),
            n0go: c(1.),
            n0sfac: c(1.),
            work1: c(1.),
            work2: c(1.),
            precg2: c(1.),
            ice: s,
            snow: s,
            graupel: s,
        };
        let p = DepSubParams {
            g2pmi: 1.,
            precs1: 1.,
            precs2: 1.,
            precg1: 1.,
            qcrmin: 1e-9,
        };
        let out = dep_sub(&tape, x, p, 1.);
        assert!((out.pidep.value() - 0.4).abs() < 1e-12 && !out.ifsat);
        assert!((tape.jvp(&[(rh, 1.)], &[out.pidep]).unwrap()[0] - 4.).abs() < 1e-12);
        let blocked = dep_sub(&tape, DepSubInputs { ifsat: true, ..x }, p, 1.);
        assert_eq!(blocked.pidep.value(), 0.);
    }
}

/// DSD quantities used in collection. All slopes and intercepts are supplied
/// by the caller using the same volume/mass conventions as the oracle.
#[derive(Clone, Copy)]
pub struct CollectionSlope<'g> {
    pub slope: Var<'g>,
    pub slope2: Var<'g>,
    pub slope3: Var<'g>,
    pub slopemu: Var<'g>,
    pub sloped: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct IceAccretionParams {
    pub cmi: f64,
    pub cmr: f64,
    /// Gamma coefficients ordered g1, g2, g3.
    pub rain: [f64; 3],
    pub ice: [f64; 3],
    pub ice_mass: [f64; 3],
    pub rain_mass: [f64; 3],
    pub eacri: f64,
    pub eacir: f64,
    pub qmin: f64,
    pub qcrmin: f64,
}
#[derive(Clone, Copy)]
pub struct IceAccretionInputs<'g> {
    pub qi: Var<'g>,
    pub qr: Var<'g>,
    pub den: Var<'g>,
    pub n0i: Var<'g>,
    pub n0r: Var<'g>,
    pub vt_i: Var<'g>,
    pub vt_r: Var<'g>,
    pub ice: CollectionSlope<'g>,
    pub rain: CollectionSlope<'g>,
}
// Written in source multiplication order; not factored or reassociated.
fn collection_factor<'g>(
    collector: CollectionSlope<'g>,
    collected: CollectionSlope<'g>,
    a: [f64; 3],
    b: [f64; 3],
) -> Var<'g> {
    a[2] * collector.slopemu
        * collector.slope3
        * b[0]
        * collected.sloped
        * collected.slopemu
        * collected.slope
        + 2. * a[1]
            * collector.slopemu
            * collector.slope2
            * b[1]
            * collected.sloped
            * collected.slopemu
            * collected.slope2
        + a[0]
            * collector.slopemu
            * collector.slope
            * b[2]
            * collected.sloped
            * collected.slopemu
            * collected.slope3
}
fn wilt<'g>(ratio: Var<'g>) -> Var<'g> {
    ratio.clamp(0., 1.).powf(2.)
}

/// Cloud ice collected by rain (praci) and rain collected by ice (piacr).
/// Each rate has its own departure cap; the caller must resolve shared budgets.
pub fn ice_accretion<'g>(
    tape: &'g Tape,
    x: IceAccretionInputs<'g>,
    p: IceAccretionParams,
    dt: f64,
) -> (Var<'g>, Var<'g>) {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    if !(x.qi.value() > tape.constant(p.qmin).value()
        && x.qr.value() > tape.constant(p.qcrmin).value())
    {
        return (z, z);
    }
    let den = x.den.maxf(p.qcrmin);
    let qi = x.qi.maxf(p.qcrmin);
    let qr = x.qr.maxf(p.qcrmin);
    let pr = std::f64::consts::PI * p.cmi * x.n0i * x.n0r * (x.vt_r - x.vt_i).abs() / (4. * den)
        * collection_factor(x.rain, x.ice, p.rain, p.ice_mass)
        * p.eacri;
    let pi = std::f64::consts::PI * p.cmr * x.n0i * x.n0r * (x.vt_i - x.vt_r).abs() / (4. * den)
        * collection_factor(x.ice, x.rain, p.ice, p.rain_mass)
        * p.eacir;
    (
        (pr * wilt(qr / qi)).min(x.qi / dt),
        (pi * wilt(qi / qr)).min(x.qr / dt),
    )
}

#[derive(Clone, Copy)]
pub struct IceToSnowGraupelParams {
    pub cmi: f64,
    pub snow: [f64; 3],
    pub graupel: [f64; 3],
    pub ice_mass: [f64; 3],
    pub qmin: f64,
    pub qcrmin: f64,
}
#[derive(Clone, Copy)]
pub struct IceToSnowGraupelInputs<'g> {
    pub qi: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub den: Var<'g>,
    pub n0i: Var<'g>,
    pub n0s: Var<'g>,
    pub n0g: Var<'g>,
    pub n0sfac: Var<'g>,
    pub supcol: Var<'g>,
    pub vt_i: Var<'g>,
    pub vt_s: Var<'g>,
    pub vt_g: Var<'g>,
    pub ice: CollectionSlope<'g>,
    pub snow: CollectionSlope<'g>,
    pub graupel: CollectionSlope<'g>,
}
/// Snow and graupel collection of cloud ice: returns (psaci, pgaci).
pub fn ice_to_snow_graupel<'g>(
    tape: &'g Tape,
    x: IceToSnowGraupelInputs<'g>,
    p: IceToSnowGraupelParams,
    dt: f64,
) -> (Var<'g>, Var<'g>) {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    let qi = x.qi.maxf(p.qcrmin);
    let den = x.den.maxf(p.qcrmin);
    let e = (0.07 * (-x.supcol)).clamp(-80., 80.).exp();
    let ps = if x.qi.value() > tape.constant(p.qmin).value()
        && x.qs.value() > tape.constant(p.qcrmin).value()
    {
        let raw = std::f64::consts::PI * p.cmi * x.n0i * x.n0s * x.n0sfac * (x.vt_s - x.vt_i).abs()
            / (4. * den)
            * collection_factor(x.snow, x.ice, p.snow, p.ice_mass)
            * e;
        (raw * wilt(x.qs.maxf(p.qcrmin) / qi)).min(x.qi / dt)
    } else {
        z
    };
    let pg = if x.qi.value() > tape.constant(p.qmin).value()
        && x.qg.value() > tape.constant(p.qcrmin).value()
    {
        let raw = std::f64::consts::PI * p.cmi * x.n0i * x.n0g * (x.vt_g - x.vt_i).abs()
            / (4. * den)
            * collection_factor(x.graupel, x.ice, p.graupel, p.ice_mass)
            * e;
        (raw * wilt(x.qg.maxf(p.qcrmin) / qi)).min(x.qi / dt)
    } else {
        z
    };
    (ps, pg)
}

#[derive(Clone, Copy)]
pub struct HallettMossopInputs<'g> {
    pub paacw: Var<'g>,
    pub psacr: Var<'g>,
    pub pgacr: Var<'g>,
    pub qc: Var<'g>,
    pub qr: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub t: Var<'g>,
    pub den: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct HallettMossop<'g> {
    pub pmulcs: Var<'g>,
    pub pmulrs: Var<'g>,
    pub pmulcg: Var<'g>,
    pub pmulrg: Var<'g>,
    pub nmulcs: Var<'g>,
    pub nmulrs: Var<'g>,
    pub nmulcg: Var<'g>,
    pub nmulrg: Var<'g>,
    pub paacw_adj: Var<'g>,
    pub psacr_adj: Var<'g>,
    pub pgacr_adj: Var<'g>,
}
/// Hallett–Mossop splinter rates and residual collection rates. Number is
/// per volume per second. The oracle's number rate is not recomputed when
/// the splinter mass is capped. Snow consumes paacw before graupel does.
pub fn hallett_mossop<'g>(tape: &'g Tape, x: HallettMossopInputs<'g>) -> HallettMossop<'g> {
    let z = tape.constant(0.);
    let lo = tape.constant(265.16);
    let mid = tape.constant(268.16);
    let hi = tape.constant(270.16);
    let fmul = if x.t.value() > mid.value() && x.t.value() <= hi.value() {
        (hi - x.t) / 2.
    } else if x.t.value() >= lo.value() && x.t.value() <= mid.value() {
        (x.t - lo) / 3.
    } else {
        z
    };
    let ri = 5e-6_f32;
    let mispl = ((((4f32 / 3.) * std::f32::consts::PI) * 500.) * ((ri * ri) * ri)) as f64;
    let band = x.t.value() > lo.value() && x.t.value() < hi.value();
    let droplets = x.qc.value() >= tape.constant(0.5e-3).value()
        || x.qr.value() >= tape.constant(0.1e-3).value();
    let snow = x.qs.value() >= tape.constant(0.1e-3).value()
        && droplets
        && (x.paacw.value() > 0. || x.psacr.value() > 0.)
        && band;
    let graupel = x.qg.value() >= tape.constant(0.1e-3).value()
        && droplets
        && (x.paacw.value() > 0. || x.pgacr.value() > 0.)
        && band;
    let part = |rate: Var<'g>, active: bool| {
        if active && rate.value() > 0. {
            let n = 35.0e4 * rate * fmul * 1000.;
            ((n * mispl).min(rate), n * x.den)
        } else {
            (z, z)
        }
    };
    let (pmulcs, nmulcs) = part(x.paacw, snow);
    let (pmulrs, nmulrs) = part(x.psacr, snow);
    let (pmulcg, nmulcg) = part(x.paacw - pmulcs, graupel);
    let (pmulrg, nmulrg) = part(x.pgacr, graupel);
    HallettMossop {
        pmulcs,
        pmulrs,
        pmulcg,
        pmulrg,
        nmulcs,
        nmulrs,
        nmulcg,
        nmulrg,
        paacw_adj: x.paacw - pmulcs - pmulcg,
        psacr_adj: x.psacr - pmulrs,
        pgacr_adj: x.pgacr - pmulrg,
    }
}

#[cfg(test)]
mod additional_tests {
    use super::*;
    use crate::autodiff::Precision;
    #[test]
    fn hm_conserves_applied_mass_and_differentiates() {
        for precision in [Precision::F32, Precision::F64] {
            let tape = Tape::new(precision);
            let c = |x| tape.constant(x);
            let rate = tape.input(0.001);
            let x = HallettMossopInputs {
                paacw: rate,
                psacr: c(0.002),
                pgacr: c(0.003),
                qc: c(0.001),
                qr: c(0.),
                qs: c(0.001),
                qg: c(0.001),
                t: c(268.16),
                den: c(1.),
            };
            let o = hallett_mossop(&tape, x);
            assert!(o.pmulcs.value() > 0. && o.pmulcg.value() > 0.);
            assert!(
                (o.paacw_adj.value() + o.pmulcs.value() + o.pmulcg.value() - rate.value()).abs()
                    < 1e-9
            );
            let j = tape
                .jvp(&[(rate, 1.)], &[o.paacw_adj, o.pmulcs, o.pmulcg])
                .unwrap();
            assert!((j.iter().sum::<f64>() - 1.).abs() < 1e-6);
            let inactive = hallett_mossop(&tape, HallettMossopInputs { t: c(270.16), ..x });
            assert_eq!(inactive.pmulcs.value(), 0.);
        }
    }
    #[test]
    fn collection_active_and_wilt_derivative() {
        let tape = Tape::new(Precision::F64);
        let c = |x| tape.constant(x);
        let qr = tape.input(0.5);
        let s = CollectionSlope {
            slope: c(1.),
            slope2: c(1.),
            slope3: c(1.),
            slopemu: c(1.),
            sloped: c(1.),
        };
        let x = IceAccretionInputs {
            qi: c(1.),
            qr,
            den: c(1.),
            n0i: c(0.01),
            n0r: c(0.01),
            vt_i: c(0.),
            vt_r: c(1.),
            ice: s,
            rain: s,
        };
        let p = IceAccretionParams {
            cmi: 1.,
            cmr: 1.,
            rain: [1.; 3],
            ice: [1.; 3],
            ice_mass: [1.; 3],
            rain_mass: [1.; 3],
            eacri: 1.,
            eacir: 1.,
            qmin: 1e-15,
            qcrmin: 1e-9,
        };
        let (pr, pi) = ice_accretion(&tape, x, p, 1.);
        assert!(pr.value() > 0. && pi.value() > 0.);
        let j = tape.jvp(&[(qr, 1.)], &[pr]).unwrap()[0];
        assert!((j - 4. * pr.value()).abs() < 1e-14);
        assert_eq!(
            ice_accretion(&tape, IceAccretionInputs { qr: c(0.), ..x }, p, 1.)
                .0
                .value(),
            0.
        );
    }
}

#[derive(Clone, Copy)]
pub struct NumberAccretionParams {
    pub rain: [f64; 3],
    pub ice: [f64; 3],
    pub snow: [f64; 3],
    pub graupel: [f64; 3],
    pub eacri: f64,
    pub eacir: f64,
    pub n0s: f64,
    pub n0g: f64,
    pub ncmin: f64,
    pub nrmin: f64,
    pub qcrmin: f64,
}
#[derive(Clone, Copy)]
pub struct NumberAccretionInputs<'g> {
    pub qi: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub qr: Var<'g>,
    pub ni: Var<'g>,
    pub nr: Var<'g>,
    pub n0i: Var<'g>,
    pub n0r: Var<'g>,
    pub n0sfac: Var<'g>,
    pub supcol: Var<'g>,
    pub vt_i: Var<'g>,
    pub vt_r: Var<'g>,
    pub vt_s: Var<'g>,
    pub vt_g: Var<'g>,
    pub ice: CollectionSlope<'g>,
    pub rain: CollectionSlope<'g>,
    pub snow: CollectionSlope<'g>,
    pub graupel: CollectionSlope<'g>,
}
fn number_factor<'g>(
    a: CollectionSlope<'g>,
    b: CollectionSlope<'g>,
    ga: [f64; 3],
    gb: [f64; 3],
) -> Var<'g> {
    ga[2] * a.slopemu * a.slope3 * gb[0] * b.slopemu * b.slope
        + 2. * ga[1] * a.slopemu * a.slope2 * gb[1] * b.slopemu * b.slope2
        + ga[0] * a.slopemu * a.slope * gb[2] * b.slopemu * b.slope3
}
/// Returns rain/ice, ice/rain, snow/ice and graupel/ice number rates.
/// `ncmin` may be overridden per cell for land/sea settings.
pub fn number_accretion<'g>(
    tape: &'g Tape,
    x: NumberAccretionInputs<'g>,
    p: NumberAccretionParams,
    ncmin: Option<f64>,
    dt: f64,
) -> (Var<'g>, Var<'g>, Var<'g>, Var<'g>) {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    if !(x.supcol.value() > 0. && x.ni.value() > tape.constant(ncmin.unwrap_or(p.ncmin)).value()) {
        return (z, z, z, z);
    }
    let qi = x.qi.maxf(p.qcrmin);
    let qr = x.qr.maxf(p.qcrmin);
    let e = (0.07 * (-x.supcol)).clamp(-80., 80.).exp();
    let (nraci, niacr) = if x.nr.value() > tape.constant(p.nrmin).value() {
        let nr = std::f64::consts::PI
            * x.n0i
            * x.n0r
            * p.eacri
            * (x.vt_r - x.vt_i).abs()
            * number_factor(x.rain, x.ice, p.rain, p.ice)
            / 4.;
        let ni = std::f64::consts::PI
            * x.n0i
            * x.n0r
            * p.eacir
            * (x.vt_i - x.vt_r).abs()
            * number_factor(x.ice, x.rain, p.ice, p.rain)
            / 4.;
        (
            (nr * wilt(qr / qi)).min(x.ni / dt),
            (ni * wilt(qi / qr)).min(x.nr / dt),
        )
    } else {
        (z, z)
    };
    let nsaci = if x.qs.value() > tape.constant(p.qcrmin).value() {
        let n = std::f64::consts::PI
            * x.n0i
            * p.n0s
            * x.n0sfac
            * e
            * (x.vt_s - x.vt_i).abs()
            * number_factor(x.snow, x.ice, p.snow, p.ice)
            / 4.;
        (n * wilt(x.qs.maxf(p.qcrmin) / qi)).min(x.ni / dt)
    } else {
        z
    };
    let ngaci = if x.qg.value() > tape.constant(p.qcrmin).value() {
        let n = std::f64::consts::PI
            * x.n0i
            * p.n0g
            * e
            * (x.vt_g - x.vt_i).abs()
            * number_factor(x.graupel, x.ice, p.graupel, p.ice)
            / 4.;
        (n * wilt(x.qg.maxf(p.qcrmin) / qi)).min(x.ni / dt)
    } else {
        z
    };
    (nraci, niacr, nsaci, ngaci)
}

#[cfg(test)]
mod number_tests {
    use super::*;
    use crate::autodiff::Precision;
    #[test]
    fn number_rain_active_and_cold_gate() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let qr = tape.input(0.5);
        let s = CollectionSlope {
            slope: c(1.),
            slope2: c(1.),
            slope3: c(1.),
            slopemu: c(1.),
            sloped: c(1.),
        };
        let x = NumberAccretionInputs {
            qi: c(1.),
            qs: c(0.),
            qg: c(0.),
            qr,
            ni: c(100.),
            nr: c(100.),
            n0i: c(0.01),
            n0r: c(0.01),
            n0sfac: c(1.),
            supcol: c(1.),
            vt_i: c(0.),
            vt_r: c(1.),
            vt_s: c(1.),
            vt_g: c(1.),
            ice: s,
            rain: s,
            snow: s,
            graupel: s,
        };
        let p = NumberAccretionParams {
            rain: [1.; 3],
            ice: [1.; 3],
            snow: [1.; 3],
            graupel: [1.; 3],
            eacri: 1.,
            eacir: 1.,
            n0s: 1.,
            n0g: 1.,
            ncmin: 1.,
            nrmin: 1.,
            qcrmin: 1e-9,
        };
        let out = number_accretion(&tape, x, p, None, 1.);
        assert!(
            out.0.value() > 0. && out.1.value() > 0. && out.2.value() == 0. && out.3.value() == 0.
        );
        let j = tape.jvp(&[(qr, 1.)], &[out.0]).unwrap()[0];
        assert!((j - 4. * out.0.value()).abs() < 1e-14);
        assert_eq!(
            number_accretion(
                &tape,
                NumberAccretionInputs { supcol: c(0.), ..x },
                p,
                None,
                1.
            )
            .0
            .value(),
            0.
        );
    }
}

#[derive(Clone, Copy)]
pub struct RimingSlope<'g> {
    pub slope3: Var<'g>,
    pub slopeb: Var<'g>,
    pub slopemu: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct CloudWaterRimingParams {
    pub avts: f64,
    pub avti: f64,
    pub g3pbs: f64,
    pub g3pbi: f64,
    pub eacsc: f64,
    pub eacgc: f64,
    pub eacic: f64,
    pub muc: f64,
    pub di50: f64,
    pub qmin: f64,
    pub qcrmin: f64,
    pub ncmin: f64,
    pub qsum_floor: f64,
}
#[derive(Clone, Copy)]
pub struct CloudWaterRimingInputs<'g> {
    pub qc: Var<'g>,
    pub nc: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub qi: Var<'g>,
    pub denfac: Var<'g>,
    pub n0so: Var<'g>,
    pub n0go: Var<'g>,
    pub n0i: Var<'g>,
    pub n0c: Var<'g>,
    pub n0sfac: Var<'g>,
    pub avtg: Var<'g>,
    pub g3pbg: Var<'g>,
    pub avedia_i: Var<'g>,
    pub supcol: Var<'g>,
    pub snow: RimingSlope<'g>,
    pub graupel: RimingSlope<'g>,
    pub ice: RimingSlope<'g>,
    pub rslopec: Var<'g>,
    pub rslopecmu: Var<'g>,
}
#[derive(Clone, Copy)]
pub struct CloudWaterRiming<'g> {
    pub psacw: Var<'g>,
    pub nsacw: Var<'g>,
    pub pgacw: Var<'g>,
    pub ngacw: Var<'g>,
    pub paacw: Var<'g>,
    pub naacw: Var<'g>,
    pub piacw: Var<'g>,
    pub niacw: Var<'g>,
}
/// Cloud water mass and number collection by snow, graupel, and ice.
/// Mass rates are mixing ratio per second; number rates follow the oracle's
/// volume convention. Weighted paacw/naacw are alternatives to, not sums of,
/// the snow and graupel rates. The caller routes destinations and enforces
/// the combined departure budget.
pub fn cloud_water_riming<'g>(
    tape: &'g Tape,
    x: CloudWaterRimingInputs<'g>,
    p: CloudWaterRimingParams,
    ncmin: Option<f64>,
    dt: f64,
) -> CloudWaterRiming<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    let qc = x.qc.maxf(p.qcrmin);
    let qmin = tape.constant(p.qmin).value();
    let qcr = tape.constant(p.qcrmin).value();
    let nc_active = x.nc.value() > tape.constant(ncmin.unwrap_or(p.ncmin)).value();
    let mass_active = x.qc.value() > qmin;
    let sw = wilt(x.qs / qc);
    let gw = wilt(x.qg / qc);
    let iw = wilt(x.qi / qc);
    let ps = if x.qs.value() > qcr && mass_active {
        (x.snow.slope3
            * x.snow.slopeb
            * x.snow.slopemu
            * std::f64::consts::PI
            * x.n0so
            * x.n0sfac
            * p.avts
            * p.g3pbs
            * 0.25
            * p.eacsc
            * sw
            * x.qc
            * x.denfac)
            .min(x.qc / dt)
    } else {
        z
    };
    let ns = if x.qs.value() > qcr && nc_active {
        (std::f64::consts::PI * p.avts * 0.25 * p.eacsc * x.n0so * x.n0sfac * x.n0c / (p.muc + 1.)
            * p.g3pbs
            * x.snow.slope3
            * x.snow.slopeb
            * x.snow.slopemu
            * x.rslopec
            * x.rslopecmu
            * sw
            * x.denfac)
            .min(x.nc / dt)
    } else {
        z
    };
    let pg = if x.qg.value() > qcr && mass_active {
        (x.graupel.slope3
            * x.graupel.slopeb
            * x.graupel.slopemu
            * x.qc
            * std::f64::consts::PI
            * x.n0go
            * x.avtg
            * x.g3pbg
            * 0.25
            * p.eacgc
            * gw
            * x.denfac)
            .min(x.qc / dt)
    } else {
        z
    };
    let ng = if x.qg.value() > qcr && nc_active {
        (std::f64::consts::PI * x.avtg * 0.25 * p.eacgc * x.n0go * x.n0c / (p.muc + 1.)
            * x.g3pbg
            * x.graupel.slope3
            * x.graupel.slopeb
            * x.graupel.slopemu
            * x.rslopec
            * x.rslopecmu
            * gw
            * x.denfac)
            .min(x.nc / dt)
    } else {
        z
    };
    let sum = x.qs + x.qg;
    let (pa, na) = if sum.value() > tape.constant(p.qsum_floor).value() {
        (
            (x.qs * ps + x.qg * pg) / sum.maxf(p.qsum_floor),
            (x.qs * ns + x.qg * ng) / sum.maxf(p.qsum_floor),
        )
    } else {
        (z, z)
    };
    let ice_active = x.supcol.value() > 0.
        && x.qi.value() > qcr
        && x.avedia_i.value() >= tape.constant(p.di50).value();
    let pi = if ice_active && mass_active {
        (x.ice.slope3
            * x.ice.slopeb
            * x.ice.slopemu
            * std::f64::consts::PI
            * x.n0i
            * p.avti
            * p.g3pbi
            * 0.25
            * p.eacic
            * iw
            * x.qc
            * x.denfac)
            .min(x.qc / dt)
    } else {
        z
    };
    let ni = if ice_active && nc_active {
        (std::f64::consts::PI * p.avti * 0.25 * p.eacic * x.n0i * x.n0c / (p.muc + 1.)
            * p.g3pbi
            * x.ice.slope3
            * x.ice.slopeb
            * x.ice.slopemu
            * x.rslopec
            * x.rslopecmu
            * iw
            * x.denfac)
            .min(x.nc / dt)
    } else {
        z
    };
    CloudWaterRiming {
        psacw: ps,
        nsacw: ns,
        pgacw: pg,
        ngacw: ng,
        paacw: pa,
        naacw: na,
        piacw: pi,
        niacw: ni,
    }
}

#[derive(Clone, Copy)]
pub struct RainSnowGraupelCollectionParams {
    pub cms: f64,
    pub cmr: f64,
    pub snow: [f64; 3],
    pub rain: [f64; 3],
    pub graupel: [f64; 3],
    pub snow_mass: [f64; 3],
    pub rain_mass: [f64; 3],
    pub eacrs: f64,
    pub eacsr: f64,
    pub eacgr: f64,
    pub qcrmin: f64,
    pub nrmin: f64,
}
#[derive(Clone, Copy)]
pub struct RainSnowGraupelCollectionInputs<'g> {
    pub qr: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub nr: Var<'g>,
    pub den: Var<'g>,
    pub n0r: Var<'g>,
    pub n0so: Var<'g>,
    pub n0go: Var<'g>,
    pub n0sfac: Var<'g>,
    pub supcol: Var<'g>,
    pub vt_r: Var<'g>,
    pub vt_s: Var<'g>,
    pub vt_g: Var<'g>,
    pub rain: CollectionSlope<'g>,
    pub snow: CollectionSlope<'g>,
    pub graupel: CollectionSlope<'g>,
}
#[derive(Clone, Copy)]
pub struct RainSnowGraupelCollection<'g> {
    pub pracs: Var<'g>,
    pub nracs: Var<'g>,
    pub psacr: Var<'g>,
    pub nsacr: Var<'g>,
    pub pgacr: Var<'g>,
    pub ngacr: Var<'g>,
}
fn rsg_mass_factor<'g>(
    a: CollectionSlope<'g>,
    b: CollectionSlope<'g>,
    ga: [f64; 3],
    gb: [f64; 3],
) -> Var<'g> {
    ga[2] * gb[0] * a.slope3 * a.slopemu * b.sloped * b.slopemu * b.slope
        + 2. * ga[1] * gb[1] * a.slope2 * a.slopemu * b.sloped * b.slopemu * b.slope2
        + ga[0] * gb[2] * a.slope * a.slopemu * b.sloped * b.slopemu * b.slope3
}
fn rsg_number_factor<'g>(
    a: CollectionSlope<'g>,
    b: CollectionSlope<'g>,
    ga: [f64; 3],
    gb: [f64; 3],
) -> Var<'g> {
    ga[2] * gb[0] * a.slope3 * a.slopemu * b.slope * b.slopemu
        + 2. * ga[1] * gb[1] * a.slope2 * a.slopemu * b.slope2 * b.slopemu
        + ga[0] * gb[2] * a.slope * a.slopemu * b.slope3 * b.slopemu
}
/// Snow/rain and graupel/rain mass and number collection rates. `nracs`
/// remains zero as in the reference; destination and shared budget are caller-owned.
pub fn rain_snow_graupel_collection<'g>(
    tape: &'g Tape,
    x: RainSnowGraupelCollectionInputs<'g>,
    p: RainSnowGraupelCollectionParams,
    dt: f64,
) -> RainSnowGraupelCollection<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = tape.constant(0.);
    let qcr = tape.constant(p.qcrmin).value();
    let den = x.den.maxf(p.qcrmin);
    let qr = x.qr.maxf(p.qcrmin);
    let qs = x.qs.maxf(p.qcrmin);
    let qg = x.qg.maxf(p.qcrmin);
    let sr = x.qs.value() > qcr && x.qr.value() > qcr;
    let gr = x.qg.value() > qcr && x.qr.value() > qcr;
    let pracs = if sr && x.supcol.value() > 0. {
        let raw =
            std::f64::consts::PI * p.cms * x.n0so * x.n0sfac * x.n0r * (x.vt_r - x.vt_s).abs()
                / (4. * den)
                * rsg_mass_factor(x.rain, x.snow, p.rain, p.snow_mass)
                * p.eacrs;
        (raw * wilt(qr / qs)).min(x.qs / dt)
    } else {
        z
    };
    let psacr = if sr {
        let raw =
            std::f64::consts::PI * p.cmr * x.n0r * x.n0so * x.n0sfac * (x.vt_s - x.vt_r).abs()
                / (4. * den)
                * rsg_mass_factor(x.snow, x.rain, p.snow, p.rain_mass)
                * p.eacsr;
        (raw * wilt(qs / qr)).min(x.qr / dt)
    } else {
        z
    };
    let nsacr = if x.qs.value() > qcr && x.nr.value() > tape.constant(p.nrmin).value() {
        let raw = (std::f64::consts::PI / 4.)
            * x.n0r
            * x.n0so
            * x.n0sfac
            * (x.vt_s - x.vt_r).abs()
            * rsg_number_factor(x.snow, x.rain, p.snow, p.rain)
            * p.eacsr;
        (raw * wilt(qs / qr)).min(x.nr / dt)
    } else {
        z
    };
    let pgacr = if gr {
        let raw = std::f64::consts::PI * p.cmr * x.n0r * x.n0go * (x.vt_g - x.vt_r).abs()
            / (4. * den)
            * rsg_mass_factor(x.graupel, x.rain, p.graupel, p.rain_mass)
            * p.eacgr;
        (raw * wilt(qg / qr)).min(x.qr / dt)
    } else {
        z
    };
    let ngacr = if x.qg.value() > qcr && x.nr.value() > tape.constant(p.nrmin).value() {
        let raw = (std::f64::consts::PI / 4.)
            * x.n0r
            * x.n0go
            * (x.vt_g - x.vt_r).abs()
            * rsg_number_factor(x.graupel, x.rain, p.graupel, p.rain)
            * p.eacgr;
        (raw * wilt(qg / qr)).min(x.nr / dt)
    } else {
        z
    };
    RainSnowGraupelCollection {
        pracs,
        nracs: z,
        psacr,
        nsacr,
        pgacr,
        ngacr,
    }
}

#[cfg(test)]
mod remaining_collection_tests {
    use super::*;
    use crate::autodiff::Precision;
    #[test]
    fn riming_weight_and_jvp() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let qc = tape.input(1.);
        let s = RimingSlope {
            slope3: c(1.),
            slopeb: c(1.),
            slopemu: c(1.),
        };
        let x = CloudWaterRimingInputs {
            qc,
            nc: c(1.),
            qs: c(2.),
            qg: c(0.),
            qi: c(0.),
            denfac: c(1.),
            n0so: c(0.01),
            n0go: c(1.),
            n0i: c(1.),
            n0c: c(1.),
            n0sfac: c(1.),
            avtg: c(1.),
            g3pbg: c(1.),
            avedia_i: c(1.),
            supcol: c(1.),
            snow: s,
            graupel: s,
            ice: s,
            rslopec: c(1.),
            rslopecmu: c(1.),
        };
        let p = CloudWaterRimingParams {
            avts: 1.,
            avti: 1.,
            g3pbs: 1.,
            g3pbi: 1.,
            eacsc: 1.,
            eacgc: 1.,
            eacic: 1.,
            muc: 0.,
            di50: 0.1,
            qmin: 1e-15,
            qcrmin: 1e-9,
            ncmin: 0.,
            qsum_floor: 1e-15,
        };
        let out = cloud_water_riming(&tape, x, p, None, 1.);
        assert!((out.psacw.value() - std::f64::consts::PI * 0.01 * 0.25).abs() < 1e-14);
        assert_eq!(out.paacw.value(), out.psacw.value());
        assert!(
            (tape.jvp(&[(qc, 1.)], &[out.psacw]).unwrap()[0] - out.psacw.value()).abs() < 1e-14
        );
        assert_eq!(out.piacw.value(), 0.);
    }
    #[test]
    fn collection_value_derivative_and_warm_gate() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let qr = tape.input(0.5);
        let s = CollectionSlope {
            slope: c(1.),
            slope2: c(1.),
            slope3: c(1.),
            slopemu: c(1.),
            sloped: c(1.),
        };
        let x = RainSnowGraupelCollectionInputs {
            qr,
            qs: c(1.),
            qg: c(1.),
            nr: c(10.),
            den: c(1.),
            n0r: c(0.01),
            n0so: c(0.01),
            n0go: c(0.01),
            n0sfac: c(1.),
            supcol: c(1.),
            vt_r: c(1.),
            vt_s: c(0.),
            vt_g: c(0.),
            rain: s,
            snow: s,
            graupel: s,
        };
        let p = RainSnowGraupelCollectionParams {
            cms: 1.,
            cmr: 1.,
            snow: [1.; 3],
            rain: [1.; 3],
            graupel: [1.; 3],
            snow_mass: [1.; 3],
            rain_mass: [1.; 3],
            eacrs: 1.,
            eacsr: 1.,
            eacgr: 1.,
            qcrmin: 1e-9,
            nrmin: 0.,
        };
        let o = rain_snow_graupel_collection(&tape, x, p, 1.);
        assert!((o.pracs.value() - std::f64::consts::PI * 0.0001 * 0.25).abs() < 1e-14);
        assert_eq!(o.nracs.value(), 0.);
        assert!(o.psacr.value() > 0. && o.pgacr.value() > 0.);
        assert!(
            (tape.jvp(&[(qr, 1.)], &[o.pracs]).unwrap()[0] - 4. * o.pracs.value()).abs() < 1e-14
        );
        let warm = rain_snow_graupel_collection(
            &tape,
            RainSnowGraupelCollectionInputs {
                supcol: c(-1.),
                ..x
            },
            p,
            1.,
        );
        assert_eq!(warm.pracs.value(), 0.);
        assert!(warm.psacr.value() > 0.);
    }
}

// Values are evaluated by oracle/kdm6/cold.py default_*_params, including
// its REAL(4)-evaluated gamma coefficients; arrays are ordered g1, g2, g3.
impl Default for IceAccretionParams {
    fn default() -> Self {
        Self {
            cmi: 261.79938779914943,
            cmr: 523.5987755982989,
            rain: [1., 2., 6.],
            ice: [1., 1., 2.],
            ice_mass: [6., 24., 120.00000762939453],
            rain_mass: [24., 120.00000762939453, 720.0000610351562],
            eacri: 1.,
            eacir: 1.,
            qmin: 1e-15,
            qcrmin: 1e-9,
        }
    }
}
impl Default for IceToSnowGraupelParams {
    fn default() -> Self {
        Self {
            cmi: 261.79938779914943,
            snow: [1., 1., 2.],
            graupel: [1., 1., 2.],
            ice_mass: [6., 24., 120.00000762939453],
            qmin: 1e-15,
            qcrmin: 1e-9,
        }
    }
}
impl Default for NumberAccretionParams {
    fn default() -> Self {
        Self {
            rain: [1., 2., 6.],
            ice: [1., 1., 2.],
            snow: [1., 1., 2.],
            graupel: [1., 1., 2.],
            eacri: 1.,
            eacir: 1.,
            n0s: 2000000.,
            n0g: 4000000.,
            ncmin: 0.01,
            nrmin: 0.01,
            qcrmin: 1e-9,
        }
    }
}
impl Default for CloudWaterRimingParams {
    fn default() -> Self {
        Self {
            avts: 11.72,
            avti: 2710.,
            g3pbs: 3.013315439224243,
            g3pbi: 6.,
            eacsc: 1.,
            eacgc: 1.,
            eacic: 1.,
            muc: 2.,
            di50: 5e-5,
            qmin: 1e-15,
            qcrmin: 1e-9,
            ncmin: 0.01,
            qsum_floor: 1e-15,
        }
    }
}
impl Default for RainSnowGraupelCollectionParams {
    fn default() -> Self {
        Self {
            cms: 52.35987755982989,
            cmr: 523.5987755982989,
            snow: [1., 1., 2.],
            rain: [1., 2., 6.],
            graupel: [1., 1., 2.],
            snow_mass: [6., 24., 120.00000762939453],
            rain_mass: [24., 120.00000762939453, 720.0000610351562],
            eacrs: 1.,
            eacsr: 1.,
            eacgr: 1.,
            qcrmin: 1e-9,
            nrmin: 0.01,
        }
    }
}
