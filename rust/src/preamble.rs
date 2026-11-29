//! Scalar entry diagnostics for KDM6 thermodynamics and hydrometeor geometry.
//!
//! This performs one read-only diagnosis of the current layer. Coordinator
//! re-slopes must retain the entry-staged thermodynamics and persistent ProgB
//! fields as required by their caller. The f32 path does not yet reproduce the
//! source's mixed f32/f64 intermediate arithmetic.

use crate::autodiff::{Tape, Var};
use crate::cloud_dsd::{self, CloudDsdParams};
use crate::coord_types::Layer;
use crate::progb::{self, ProgBOutputs, ProgBParams};
use crate::slope::{self, SlopeInputs, SlopeOutputs, SlopeParams};
use crate::thermo::{self, ThermoParams};

#[derive(Clone, Copy)]
pub struct Pre<'g> {
    pub cpm: Var<'g>,
    pub xl: Var<'g>,
    pub supcol: Var<'g>,
    pub qs1: Var<'g>,
    pub qs2: Var<'g>,
    pub rh_w: Var<'g>,
    pub rh_ice: Var<'g>,
    pub supsat: Var<'g>,
    pub supsat_ice: Var<'g>,
    pub denfac: Var<'g>,
    pub work2: Var<'g>,
    pub rslopec: Var<'g>,
    pub avedia_c: Var<'g>,
    pub avedia_r: Var<'g>,
    pub sigma_c: Var<'g>,
    pub lencon: Var<'g>,
    pub lenconcr: Var<'g>,
    pub progb: ProgBOutputs<'g>,
    pub slope: SlopeOutputs<'g>,
    pub n0r: Var<'g>,
    pub n0i: Var<'g>,
    pub n0c: Var<'g>,
    pub n0so: Var<'g>,
    pub n0go: Var<'g>,
    pub work1_r: Var<'g>,
    pub work1_water: Var<'g>,
    pub work1_ice: Var<'g>,
    pub qcr: Var<'g>,
    pub avedia_i: Var<'g>,
    pub rslopecmu: Var<'g>,
    pub rslopecd: Var<'g>,
}

fn rounded_threshold(reference: Var<'_>, threshold: f64) -> f64 {
    reference.constant(threshold).value()
}

/// Diagnose the entry state using default KDM6 parameters. `land` selects the
/// continental cloud threshold; `ncmin` is the caller's per-cell floor.
pub fn diagnose_layer<'g>(
    tape: &'g Tape,
    state: Layer<'g>,
    rho: Var<'g>,
    pressure: Var<'g>,
    land: bool,
    ncmin: f64,
) -> Pre<'g> {
    diagnose_layer_with_retained(tape, state, rho, pressure, land, ncmin, None)
}

/// As `diagnose_layer`, with the previous graupel diagnostics retained on the
/// source's inactive ProgB branch. The incoming `bg` retains its own semantics.
pub fn diagnose_layer_with_retained<'g>(
    tape: &'g Tape,
    state: Layer<'g>,
    rho: Var<'g>,
    pressure: Var<'g>,
    land: bool,
    ncmin: f64,
    retained: Option<ProgBOutputs<'g>>,
) -> Pre<'g> {
    let tp = ThermoParams::default();
    let cp = CloudDsdParams::default();
    let pp = ProgBParams::default();
    let sp = SlopeParams::default();
    let cpm = thermo::compute_cpm(state.qv, &tp);
    let xl = thermo::compute_xl(state.t, &tp);
    let supcol = thermo::compute_supcol(state.t, &tp);
    let qs1 = thermo::compute_qs_water(state.t, pressure, &tp);
    let qs2 = thermo::compute_qs_ice(state.t, pressure, &tp);
    let rh_w = thermo::compute_rh(state.qv, qs1, &tp);
    let rh_ice = thermo::compute_rh(state.qv, qs2, &tp);
    let supsat = thermo::compute_supsat(state.qv, qs1, &tp);
    let supsat_ice = thermo::compute_supsat(state.qv, qs2, &tp);
    let denfac = thermo::compute_denfac(rho, &tp);
    let work2 = thermo::compute_work2_venfac(pressure, state.t, rho, &tp);

    let rslopec = cloud_dsd::cloud_slope(state.qc, state.nc, rho, ncmin, &cp);
    let avedia_c = cloud_dsd::mean_cloud_diameter(rslopec, &cp);
    let sigma_c = cloud_dsd::cloud_sigma(rslopec, &cp);
    let (lencon, lenconcr) =
        cloud_dsd::collection_threshold(state.qc, rho, avedia_c, sigma_c, 1.0e-9);
    let fresh = progb::progb_param(state.qg, state.bg, pp);
    let active = state.qg.value() > rounded_threshold(state.qg, pp.qcrmin)
        || state.bg.value() > rounded_threshold(state.bg, 1.0e-15);
    let progb = match retained {
        Some(previous) if !active => ProgBOutputs {
            bg: fresh.bg,
            ..previous
        },
        _ => fresh,
    };
    let slope = slope::diagnose(
        SlopeInputs {
            qr: state.qr,
            qs: state.qs,
            qg: state.qg,
            qi: state.qi,
            nr: state.nr,
            ni: state.ni,
            density: rho,
            density_factor: denfac,
            temperature: state.t,
            pidn0g: progb.pidn0g,
            pvtg: progb.pvtg,
            bvtg: progb.bvtg,
            rslopegbmax: progb.rslopegbmax,
        },
        &sp,
    );
    let avedia_r = cloud_dsd::mean_rain_diameter(slope.rain.inverse_slope, &cp);

    // build_default_aux's bounded intercept slopes are distinct from the
    // generally unbounded slopes used in the preamble's terminal speeds.
    let rain_inactive = state.qr.value() <= rounded_threshold(state.qr, 1.0e-9)
        || state.nr.value() <= rounded_threshold(state.nr, 0.01);
    let rslope_r = if rain_inactive {
        tape.constant(1.0 / 35000.0)
    } else {
        cloud_dsd::species_slope(state.qr, state.nr, rho, sp.pidnr, 3.0, 35000.0, 961.0)
    };
    let ice_inactive = state.qi.value() <= rounded_threshold(state.qi, 1.0e-15);
    let rslope_i = if ice_inactive {
        tape.constant(1.0 / 1820000.0)
    } else {
        cloud_dsd::species_slope(state.qi, state.ni, rho, sp.pidni, 3.0, 1820000.0, 9080.0)
    };
    let inverse_three = (1.0_f32 / 3.0_f32) as f64;
    let n0r = if state.qr.value() >= rounded_threshold(state.qr, 1.0e-9)
        && state.nr.value() >= rounded_threshold(state.nr, 0.01)
    {
        let ratio = (sp.pidnr * state.nr / (state.qr * rho).maxf(1.0e-30)).maxf(1.0e-30);
        let lamda = (ratio.ln() * inverse_three).exp().clamp(961.0, 35000.0);
        state.nr * (lamda * lamda)
    } else {
        state.nr / (rslope_r * rslope_r.maxf(1.0e-15).powf(1.0))
    };
    let n0i = if state.qi.value() >= rounded_threshold(state.qi, 1.0e-14) {
        let ratio = (sp.pidni * state.ni / (state.qi * rho).maxf(1.0e-30)).maxf(1.0e-30);
        let lamda = (ratio.ln() * inverse_three).exp().clamp(9080.0, 1820000.0);
        state.ni * lamda
    } else {
        state.ni / rslope_i
    };
    let rslopecmu = rslopec * rslopec;
    let n0c = 3.0 * state.nc / (rslopec * rslopecmu);
    let rslopecd = if rslopec.value() == rslopec.constant(1.0 / 500000.0).value() {
        tape.constant(0.0)
    } else {
        rslopec.maxf(1.0e-15).powf(3.0)
    };
    let work1_water = thermo::compute_diffac(xl, pressure, state.t, rho, qs1, &tp);
    let work1_ice = thermo::compute_diffac(tape.constant(tp.xls), pressure, state.t, rho, qs2, &tp);
    // C++ build_default_aux uses the REAL(4) powf factor on both paths.
    let avedia_i = rslope_i * (6.0_f32).powf(0.3333333_f32) as f64;
    Pre {
        cpm,
        xl,
        supcol,
        qs1,
        qs2,
        rh_w,
        rh_ice,
        supsat,
        supsat_ice,
        denfac,
        work2,
        rslopec,
        avedia_c,
        avedia_r,
        sigma_c,
        lencon,
        lenconcr,
        progb,
        slope,
        n0r,
        n0i,
        n0c,
        n0so: tape.constant(2.0e6),
        n0go: tape.constant(4.0e6),
        work1_r: work1_water,
        work1_water,
        work1_ice,
        qcr: cloud_dsd::critical_cloud_water(state.qc, !land, &cp),
        avedia_i,
        rslopecmu,
        rslopecd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Precision;

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance * expected.abs().max(1.0e-30),
            "{actual} != {expected}"
        );
    }

    fn layer(tape: &Tape) -> Layer<'_> {
        Layer {
            t: tape.input(268.0),
            qv: tape.input(0.004),
            qc: tape.input(1.0e-4),
            qr: tape.input(1.0e-4),
            qi: tape.input(4.0e-5),
            qs: tape.input(2.0e-4),
            qg: tape.input(0.0),
            nccn: tape.input(1.0e8),
            nc: tape.input(1.0e8),
            ni: tape.input(1.0e4),
            nr: tape.input(1.0e5),
            bg: tape.input(0.0),
        }
    }

    #[test]
    fn entry_diagnostics_match_oracle_fixture() {
        let tape = Tape::new(Precision::F64);
        let state = layer(&tape);
        let p = diagnose_layer(
            &tape,
            state,
            tape.constant(1.1),
            tape.constant(90000.0),
            true,
            0.01,
        );
        for (actual, expected) in [
            (p.cpm.value(), 1007.8675999999999),
            (p.xl.value(), 2512069.54),
            (p.qs1.value(), 0.0028912156176586603),
            (p.qs2.value(), 0.0027423653387872032),
            (p.denfac.value(), 1.0787197799411874),
            (p.work2.value(), 227.51679211714827),
            (p.rslopec.value(), 1.2807504898674416e-05),
            (p.n0r.value(), 50723793175147.83),
            (p.n0i.value(), 90800000.0),
            (p.n0c.value(), 1.4279982089820074e23),
            (p.work1_water.value(), 23011015.70700266),
            (p.work1_ice.value(), 26298322.965258703),
        ] {
            close(actual, expected, 2.0e-11);
        }
        assert!(
            p.qcr.value()
                > diagnose_layer(
                    &tape,
                    state,
                    tape.constant(1.1),
                    tape.constant(90000.0),
                    false,
                    0.01
                )
                .qcr
                .value()
        );
    }

    #[test]
    fn inactive_cloud_and_persistent_graupel_fields() {
        let tape = Tape::new(Precision::F64);
        let mut state = layer(&tape);
        state.qc = tape.input(0.0);
        let rho = tape.constant(1.1);
        let pressure = tape.constant(90000.0);
        let mut retained = progb::progb_param(
            tape.constant(1.0e-4),
            tape.constant(2.0e-7),
            ProgBParams::default(),
        );
        retained.pidn0g = tape.input(123.0);
        let result =
            diagnose_layer_with_retained(&tape, state, rho, pressure, true, 0.01, Some(retained));
        assert_eq!(result.rslopecd.value(), 0.0);
        assert_eq!(result.progb.pidn0g.value(), 123.0);
        assert_eq!(result.progb.bg.value(), state.bg.value());
        assert_eq!(
            tape.vjp(&[(result.progb.pidn0g, 1.0)], &[retained.pidn0g])
                .unwrap(),
            vec![1.0]
        );
    }
}
