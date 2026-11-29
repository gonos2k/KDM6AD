//! Scalar D1–D5 melting/freezing kernels. Melt and enhanced melt return rates;
//! ice melt and freezing return amounts over `dt`. The caller applies transfers,
//! heat and shared departure limits. Branch derivatives are local to the selected
//! path; ties and physical conservation across combined processes are not certified.
use crate::autodiff::Var;
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct MeltingParams {
    pub precs1: f64,
    pub precs2: f64,
    pub precg1: f64,
    pub xlf: f64,
    pub t0c: f64,
    pub qcrmin: f64,
}
impl Default for MeltingParams {
    fn default() -> Self {
        Self {
            precs1: 2.6,
            precs2: 9.344352544602991,
            precg1: 3.12,
            xlf: 350000.,
            t0c: 273.15,
            qcrmin: 1e-9,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct MeltingInputs<'g> {
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub qi: Var<'g>,
    pub ni: Var<'g>,
    pub t: Var<'g>,
    pub den: Var<'g>,
    pub rhox: Var<'g>,
    pub cpm: Var<'g>,
    pub n0so: Var<'g>,
    pub n0go: Var<'g>,
    pub n0sfac: Var<'g>,
    pub work2: Var<'g>,
    pub precg2: Var<'g>,
    pub rslope_s: Var<'g>,
    pub rslope2_s: Var<'g>,
    pub rslopeb_s: Var<'g>,
    pub rslopemu_s: Var<'g>,
    pub rslope_g: Var<'g>,
    pub rslope2_g: Var<'g>,
    pub rslopeb_g: Var<'g>,
    pub rslopemu_g: Var<'g>,
}
#[derive(Clone, Copy, Debug)]
pub struct MeltingOutputs<'g> {
    pub psmlt: Var<'g>,
    pub pgmlt: Var<'g>,
    pub pimlt_qi: Var<'g>,
    pub pimlt_ni: Var<'g>,
    pub sfac: Var<'g>,
    pub gfac: Var<'g>,
    pub delta_brs: Var<'g>,
}
fn xka<'g>(t: Var<'g>, den: Var<'g>) -> Var<'g> {
    let t = t.maxf(1.);
    let v = 1.496e-6 * (t * t.sqrt()) / (t + 120.) / den;
    1.414e3 * v * den
}
/// `work2` is the externally diagnosed ventilation factor; pressure and the
/// oracle's optional ventilation fallback are intentionally not part of this API.
pub fn melting<'g>(i: MeltingInputs<'g>, p: MeltingParams, dt: f64) -> MeltingOutputs<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = i.qs.constant(0.);
    let warm = i.t.value() > i.t.constant(p.t0c).value();
    let sa = warm && i.qs.value() > 0.;
    let ga = warm && i.qg.value() > 0.;
    let cs = i.rslope2_s * (i.rslope_s * i.rslopeb_s).maxf(p.qcrmin).sqrt() * i.rslopemu_s;
    let raw = xka(i.t, i.den) / p.xlf * (p.t0c - i.t) * i.n0sfac * PI / 2.
        * (p.precs1 * i.n0so * i.rslope2_s * i.rslopemu_s + p.precs2 * i.n0so * i.work2 * cs)
        / i.den.maxf(p.qcrmin);
    let sd = if sa { (raw * dt).max(-i.qs).min(z) } else { z };
    let psmlt = sd / dt;
    let sfac = if sa && i.qs.value() > i.qs.constant(p.qcrmin).value() {
        i.rslope_s * i.n0so * i.n0sfac / i.qs.maxf(p.qcrmin)
    } else {
        z
    };
    let t1 = i.t + (p.xlf / i.cpm) * sd;
    let cg = i.rslope2_g * (i.rslope_g * i.rslopeb_g).maxf(p.qcrmin).sqrt() * i.rslopemu_g;
    let raw = xka(t1, i.den) / p.xlf * (p.t0c - t1) * PI / 2.
        * (p.precg1 * i.n0go * i.rslope2_g * i.rslopemu_g + i.precg2 * i.n0go * i.work2 * cg)
        / i.den.maxf(p.qcrmin);
    let gd = if ga { (raw * dt).max(-i.qg).min(z) } else { z };
    let pgmlt = gd / dt;
    let gfac = if ga && i.qg.value() > i.qg.constant(p.qcrmin).value() {
        i.rslope_g * i.n0go / i.qg.maxf(p.qcrmin)
    } else {
        z
    };
    MeltingOutputs {
        psmlt,
        pgmlt,
        pimlt_qi: if warm && i.qi.value() > 0. { i.qi } else { z },
        pimlt_ni: if warm && i.qi.value() > 0. { i.ni } else { z },
        sfac,
        gfac,
        delta_brs: if ga { pgmlt / i.rhox.maxf(100.) } else { z },
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ContactParams {
    pub cmc: f64,
    pub muc: f64,
    pub g1pmc: f64,
    pub g4pmc: f64,
    pub rcn: f64,
    pub qmin: f64,
    pub ncmin: f64,
    pub supcol_threshold: f64,
}
impl Default for ContactParams {
    fn default() -> Self {
        Self {
            cmc: 523.5988159179688,
            muc: 2.,
            g1pmc: 0.8929795026779175,
            g4pmc: 1.1906394958496094,
            rcn: 1e-7,
            qmin: 1e-15,
            ncmin: 0.01,
            supcol_threshold: 2.,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ContactInputs<'g> {
    pub qc: Var<'g>,
    pub nc: Var<'g>,
    pub t: Var<'g>,
    pub p: Var<'g>,
    pub den: Var<'g>,
    pub n0c: Var<'g>,
    pub rslopec2: Var<'g>,
    pub rslopec3: Var<'g>,
    pub rslopecmu: Var<'g>,
    pub supcol: Var<'g>,
    pub ncmin: Option<Var<'g>>,
}
#[derive(Clone, Copy, Debug)]
pub struct ContactOutputs<'g> {
    pub pinuc: Var<'g>,
    pub ninuc: Var<'g>,
}
pub fn contact_freezing<'g>(i: ContactInputs<'g>, p: ContactParams, dt: f64) -> ContactOutputs<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = i.qc.constant(0.);
    let active = i.supcol.value() > i.supcol.constant(p.supcol_threshold).value()
        && i.qc.value() > i.qc.constant(p.qmin).value();
    if !active {
        return ContactOutputs { pinuc: z, ninuc: z };
    }
    let nic = (-2.80 + 0.262 * i.supcol.minf(70.)).exp() * 1000.;
    let ele1 = 7.37 * i.t / (288. * 10. * i.p) / 100.;
    let t = i.t.maxf(1.);
    let visc = 1.496e-6 * (t * t.sqrt()) / (t + 120.) / i.den;
    let difa = 9.19999938751032e-17 * i.t * (1. + ele1 / p.rcn) / (visc * i.den);
    let mass = p.cmc * difa * 2. * PI * nic * i.n0c / i.den.maxf(p.qmin) / (p.muc + 1.)
        * p.g4pmc
        * i.rslopecmu
        * i.rslopec3
        * i.rslopec2
        * dt;
    let number =
        difa * 2. * PI * nic * i.n0c / (p.muc + 1.) * p.g1pmc * i.rslopecmu * i.rslopec2 * dt;
    ContactOutputs {
        pinuc: mass.min(i.qc),
        ninuc: if i.nc.value()
            > i.ncmin
                .map_or(i.nc.constant(p.ncmin).value(), |v| v.value())
        {
            number.min(i.nc)
        } else {
            z
        },
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BiggCloudParams {
    pub cmc: f64,
    pub denr: f64,
    pub muc: f64,
    pub pfrz1: f64,
    pub pfrz2: f64,
    pub g1p2dcomuc1: f64,
    pub g1pdcomuc1: f64,
    pub qmin: f64,
    pub ncmin: f64,
}
impl Default for BiggCloudParams {
    fn default() -> Self {
        Self {
            cmc: 523.5988159179688,
            denr: 1000.,
            muc: 2.,
            pfrz1: 100.,
            pfrz2: 0.66,
            g1p2dcomuc1: 2.,
            g1pdcomuc1: 1.,
            qmin: 1e-15,
            ncmin: 0.01,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BiggCloudInputs<'g> {
    pub qc: Var<'g>,
    pub nc: Var<'g>,
    pub den: Var<'g>,
    pub n0c: Var<'g>,
    pub rslopec: Var<'g>,
    pub rslopecd: Var<'g>,
    pub rslopecmu: Var<'g>,
    pub supcol: Var<'g>,
    pub ncmin: Option<Var<'g>>,
}
#[derive(Clone, Copy, Debug)]
pub struct BiggCloudOutputs<'g> {
    pub pfrzdtc: Var<'g>,
    pub nfrzdtc: Var<'g>,
}
pub fn bigg_cloud_freezing<'g>(
    i: BiggCloudInputs<'g>,
    p: BiggCloudParams,
    dt: f64,
) -> BiggCloudOutputs<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = i.qc.constant(0.);
    if i.supcol.value() <= 0. || i.qc.value() <= i.qc.constant(p.qmin).value() {
        return BiggCloudOutputs {
            pfrzdtc: z,
            nfrzdtc: z,
        };
    }
    let f = (p.pfrz2 * i.supcol.minf(70.)).exp() - 1.;
    let mass = p.cmc * p.cmc * p.pfrz1 * i.n0c / i.den.maxf(p.qmin) / p.denr / (p.muc + 1.)
        * f
        * p.g1p2dcomuc1
        * i.rslopecmu
        * i.rslopecd
        * i.rslopecd
        * i.rslopec
        * dt;
    let number = p.cmc * p.pfrz1 * i.n0c / p.denr / (p.muc + 1.)
        * f
        * p.g1pdcomuc1
        * i.rslopecmu
        * i.rslopec
        * i.rslopecd
        * dt;
    BiggCloudOutputs {
        pfrzdtc: mass.min(i.qc),
        nfrzdtc: if i.nc.value()
            > i.ncmin
                .map_or(i.nc.constant(p.ncmin).value(), |v| v.value())
        {
            number.min(i.nc)
        } else {
            z
        },
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BiggRainParams {
    pub cmr: f64,
    pub denr: f64,
    pub pfrz1: f64,
    pub pfrz2: f64,
    pub g1pdrmr: f64,
    pub g1p2drmr: f64,
    pub qmin: f64,
    pub nrmin: f64,
}
impl Default for BiggRainParams {
    fn default() -> Self {
        Self {
            cmr: 523.5987755982989,
            denr: 1000.,
            pfrz1: 100.,
            pfrz2: 0.66,
            g1pdrmr: 24.,
            g1p2drmr: 5040.001953125,
            qmin: 1e-15,
            nrmin: 0.01,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BiggRainInputs<'g> {
    pub qr: Var<'g>,
    pub nr: Var<'g>,
    pub den: Var<'g>,
    pub n0r: Var<'g>,
    pub rslope_r: Var<'g>,
    pub rsloped_r: Var<'g>,
    pub rslopemu_r: Var<'g>,
    pub supcol: Var<'g>,
}
#[derive(Clone, Copy, Debug)]
pub struct BiggRainOutputs<'g> {
    pub pfrzdtr: Var<'g>,
    pub nfrzdtr: Var<'g>,
    pub delta_brs: Var<'g>,
}
pub fn bigg_rain_freezing<'g>(
    i: BiggRainInputs<'g>,
    p: BiggRainParams,
    dt: f64,
) -> BiggRainOutputs<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = i.qr.constant(0.);
    if i.supcol.value() <= 0. || i.qr.value() <= 0. {
        return BiggRainOutputs {
            pfrzdtr: z,
            nfrzdtr: z,
            delta_brs: z,
        };
    }
    let f = (p.pfrz2 * i.supcol.minf(70.)).exp() - 1.;
    let mass = p.cmr * p.cmr * p.pfrz1 * i.n0r / i.den.maxf(p.qmin) / p.denr
        * f
        * i.rsloped_r
        * i.rsloped_r
        * i.rslopemu_r
        * i.rslope_r
        * p.g1p2drmr
        * dt;
    let number = p.cmr / p.denr
        * p.pfrz1
        * i.n0r
        * f
        * p.g1pdrmr
        * i.rslope_r
        * i.rsloped_r
        * i.rslopemu_r
        * dt;
    let pfrzdtr = mass.min(i.qr);
    BiggRainOutputs {
        pfrzdtr,
        nfrzdtr: if i.nr.value() > i.nr.constant(p.nrmin).value() {
            number.min(i.nr)
        } else {
            z
        },
        delta_brs: pfrzdtr / p.denr,
    }
}
#[derive(Clone, Copy, Debug)]
pub struct EnhancedParams {
    pub cliq: f64,
    pub xlf: f64,
    pub qcrmin: f64,
}
impl Default for EnhancedParams {
    fn default() -> Self {
        Self {
            cliq: 4190.,
            xlf: 350000.,
            qcrmin: 1e-9,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct EnhancedInputs<'g> {
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub paacw: Var<'g>,
    pub psacr: Var<'g>,
    pub pgacr: Var<'g>,
    pub n0so: Var<'g>,
    pub n0go: Var<'g>,
    pub n0sfac: Var<'g>,
    pub rslope_s: Var<'g>,
    pub rslope_g: Var<'g>,
    pub supcol: Var<'g>,
}
#[derive(Clone, Copy, Debug)]
pub struct EnhancedOutputs<'g> {
    pub pseml: Var<'g>,
    pub nseml: Var<'g>,
    pub pgeml: Var<'g>,
    pub ngeml: Var<'g>,
}
pub fn enhanced_melting<'g>(
    i: EnhancedInputs<'g>,
    p: EnhancedParams,
    dt: f64,
) -> EnhancedOutputs<'g> {
    assert!(dt.is_finite() && dt > 0.);
    let z = i.qs.constant(0.);
    let warm = i.supcol.value() <= 0.;
    let pseml = if warm && i.qs.value() > 0. {
        (p.cliq * i.supcol * (i.paacw + i.psacr) / p.xlf)
            .max(-i.qs / dt)
            .min(z)
    } else {
        z
    };
    let pgeml = if warm && i.qg.value() > 0. {
        (p.cliq * i.supcol * (i.paacw + i.pgacr) / p.xlf)
            .max(-i.qg / dt)
            .min(z)
    } else {
        z
    };
    EnhancedOutputs {
        pseml,
        nseml: if warm && i.qs.value() > i.qs.constant(p.qcrmin).value() {
            -(i.rslope_s * i.n0so * i.n0sfac / i.qs.maxf(p.qcrmin)) * pseml
        } else {
            z
        },
        pgeml,
        ngeml: if warm && i.qg.value() > i.qg.constant(p.qcrmin).value() {
            -(i.rslope_g * i.n0go / i.qg.maxf(p.qcrmin)) * pgeml
        } else {
            z
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::{Precision, Tape};
    #[test]
    fn rain_budget_and_directional_derivative() {
        for precision in [Precision::F32, Precision::F64] {
            let tape = Tape::new(precision);
            let qr = tape.input(1e-3);
            let s = tape.input(3.);
            let c = |x| tape.constant(x);
            let i = BiggRainInputs {
                qr,
                nr: c(100.),
                den: c(1.),
                n0r: c(1e5),
                rslope_r: c(0.001),
                rsloped_r: c(1e-9),
                rslopemu_r: c(1.),
                supcol: s,
            };
            let o = bigg_rain_freezing(i, BiggRainParams::default(), 20.);
            assert!(o.pfrzdtr.value() >= 0. && o.pfrzdtr.value() <= qr.value());
            assert!((o.delta_brs.value() - o.pfrzdtr.value() / 1000.).abs() < 1e-15);
            let j = tape.jvp(&[(s, 1.)], &[o.pfrzdtr]).unwrap()[0];
            let v = tape.vjp(&[(o.pfrzdtr, 1.)], &[s]).unwrap()[0];
            assert!((j - v).abs() < 1e-12);
            assert!(j > 0.);
            if precision == Precision::F64 {
                let h = 1e-5;
                let plus = bigg_rain_freezing(
                    BiggRainInputs {
                        supcol: c(3. + h),
                        ..i
                    },
                    BiggRainParams::default(),
                    20.,
                )
                .pfrzdtr
                .value();
                let minus = bigg_rain_freezing(
                    BiggRainInputs {
                        supcol: c(3. - h),
                        ..i
                    },
                    BiggRainParams::default(),
                    20.,
                )
                .pfrzdtr
                .value();
                let fd = (plus - minus) / (2. * h);
                assert!((fd - j).abs() <= j.abs() * 1e-8);
            }
            let cold = bigg_rain_freezing(
                BiggRainInputs { supcol: c(0.), ..i },
                BiggRainParams::default(),
                20.,
            );
            assert_eq!(cold.pfrzdtr.value(), 0.);
        }
    }
    #[test]
    fn enhanced_limits() {
        let tape = Tape::new(Precision::F64);
        let c = |x| tape.constant(x);
        let qs = tape.input(0.001);
        let i = EnhancedInputs {
            qs,
            qg: c(0.002),
            paacw: c(1.),
            psacr: c(1.),
            pgacr: c(1.),
            n0so: c(1.),
            n0go: c(1.),
            n0sfac: c(1.),
            rslope_s: c(1.),
            rslope_g: c(1.),
            supcol: c(-10.),
        };
        let o = enhanced_melting(i, EnhancedParams::default(), 10.);
        assert_eq!(o.pseml.value(), -0.0001);
        assert_eq!(o.pgeml.value(), -0.0002);
        assert!((tape.jvp(&[(qs, 1.)], &[o.pseml]).unwrap()[0] + 0.1).abs() < 1e-14);
    }
}
