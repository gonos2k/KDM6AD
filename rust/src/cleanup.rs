//! Post-rate KDM reclassification, threshold cleanup, and DSD number limits.
//!
//! These operations follow the active scalar branches of
//! `oracle/kdm6/coordinator.py`. The caller owns coordinator ordering.
//! Reclassification transfers the listed mass/number moments, while threshold
//! cleanup can remove a residual and DSD limiters may alter number. Thus a
//! successful evaluation does not by itself certify a closed physical budget.

use crate::autodiff::Var;
use crate::coord_types::Layer;

const FLOOR: f64 = 1.0e-30;
const PIDNC: f64 = 523.5988159179688;
const PIDNR: f64 = 12566.37109375;
const PIDNI: f64 = 1570.79638671875;
const INV_DM: f64 = 0.3333333432674408;
const ICE_DIAMETER_FACTOR: f64 = 1.8171205520629883;
const RAIN_DIAMETER_FACTOR: f64 = 2.8844990730285645;
const LAMDAC_MIN: f64 = 12000.0;
const LAMDAC_MAX: f64 = 500000.0;
const LAMDAR_MIN: f64 = 961.0;
const LAMDAR_MAX: f64 = 35000.0;
const LAMDAI_MIN: f64 = 9080.0;
const LAMDAI_MAX: f64 = 1820000.0;
const NCMIN: f64 = 0.01;
const NRMIN: f64 = 0.01;
const NRMAX: f64 = 5.0e7;
const NCMAX: f64 = 5.0e10;

#[derive(Clone, Copy, Debug)]
pub struct CleanupParams {
    pub qmin: f64,
    pub qcrmin: f64,
    pub ice_diameter_threshold: f64,
    pub rain_diameter_threshold: f64,
    pub t0c: f64,
}

impl Default for CleanupParams {
    fn default() -> Self {
        Self {
            qmin: 1.0e-15,
            qcrmin: 1.0e-9,
            ice_diameter_threshold: 200.0e-6,
            rain_diameter_threshold: 82.0e-6,
            t0c: 273.15,
        }
    }
}

/// Reclassify cold large ice to snow, returning the updated native state.
/// The decision uses post-update mass, number and density. All ice mass moves
/// into snow and ice number is cleared when the gate fires.
pub fn reclassify_large_ice_to_snow<'g>(
    state: Layer<'g>,
    density: Var<'g>,
    params: &CleanupParams,
) -> Layer<'g> {
    let ice_active = state.qi.value() > state.qi.constant(params.qmin).value()
        && state.ni.value() > 0.0
        && density.value() > 0.0;
    let ratio = (PIDNI * state.ni.clamp(0.0, f64::INFINITY)
        / (state.qi * density).clamp(FLOOR, f64::INFINITY))
    .clamp(FLOOR, f64::INFINITY);
    let lambda = (ratio.ln() * INV_DM).exp();
    let inverse =
        (1.0 / lambda.clamp(FLOOR, f64::INFINITY)).clamp(1.0 / LAMDAI_MAX, 1.0 / LAMDAI_MIN);
    let diameter = inverse * ICE_DIAMETER_FACTOR;
    let transfers = ice_active
        && state.t.value() < state.t.constant(params.t0c).value()
        && diameter.value() >= diameter.constant(params.ice_diameter_threshold).value();
    let mask = if transfers { 1.0 } else { 0.0 };
    Layer {
        qs: state.qs + state.qi * mask,
        qi: state.qi * (1.0 - mask),
        ni: state.ni * (1.0 - mask),
        ..state
    }
}

/// Return small rain droplets to the cloud-water and cloud-number fields.
pub fn reclassify_small_rain_to_cloud<'g>(
    state: Layer<'g>,
    density: Var<'g>,
    params: &CleanupParams,
) -> Layer<'g> {
    let active = state.qr.value() > state.qr.constant(params.qcrmin).value()
        && state.nr.value() > 0.0
        && density.value() > 0.0;
    let ratio = (PIDNR * state.nr.clamp(0.0, f64::INFINITY)
        / (state.qr * density).clamp(FLOOR, f64::INFINITY))
    .clamp(FLOOR, f64::INFINITY);
    let lambda = (ratio.ln() * INV_DM).exp();
    let inverse = (1.0 / lambda.clamp(FLOOR, f64::INFINITY)).minf(1.0e-3);
    let diameter = inverse * RAIN_DIAMETER_FACTOR;
    let transfers =
        active && diameter.value() <= diameter.constant(params.rain_diameter_threshold).value();
    let mask = if transfers { 1.0 } else { 0.0 };
    Layer {
        qc: state.qc + state.qr * mask,
        qr: state.qr * (1.0 - mask),
        nc: state.nc + state.nr * mask,
        nr: state.nr * (1.0 - mask),
        ..state
    }
}

/// Clear sub-threshold condensate and the paired cloud/rain/ice numbers.
/// Vapor, CCN and graupel volume are returned unchanged by this operation.
pub fn apply_threshold_cleanup<'g>(state: Layer<'g>, params: &CleanupParams) -> Layer<'g> {
    let qc = if state.qc.value() > state.qc.constant(params.qmin).value() {
        1.0
    } else {
        0.0
    };
    let qi = if state.qi.value() > state.qi.constant(params.qmin).value() {
        1.0
    } else {
        0.0
    };
    let qr = if state.qr.value() > state.qr.constant(params.qcrmin).value() {
        1.0
    } else {
        0.0
    };
    let qs = if state.qs.value() > state.qs.constant(params.qcrmin).value() {
        1.0
    } else {
        0.0
    };
    let qg = if state.qg.value() > state.qg.constant(params.qcrmin).value() {
        1.0
    } else {
        0.0
    };
    Layer {
        qc: state.qc * qc,
        nc: state.nc * qc,
        qi: state.qi * qi,
        ni: state.ni * qi,
        qr: state.qr * qr,
        nr: state.nr * qr,
        qs: state.qs * qs,
        qg: state.qg * qg,
        ..state
    }
}

fn limited_number<'g>(
    mass: Var<'g>,
    number: Var<'g>,
    density: Var<'g>,
    pidn: f64,
    low: f64,
    high: f64,
    mass_threshold: f64,
    number_threshold: f64,
) -> Var<'g> {
    if !(mass.value() >= mass.constant(mass_threshold).value()
        && number.value() >= number.constant(number_threshold).value())
    {
        return number;
    }
    let ratio =
        (pidn * number / (mass * density).clamp(FLOOR, f64::INFINITY)).clamp(FLOOR, f64::INFINITY);
    let lambda = (ratio.ln() * INV_DM).exp();
    if lambda.value() <= lambda.constant(low).value() {
        density * mass * low.powf(3.0) / pidn
    } else if lambda.value() >= lambda.constant(high).value() {
        density * mass * high.powf(3.0) / pidn
    } else {
        number
    }
}

/// Apply rain/cloud/ice lambda limits and rain/cloud absolute number caps.
/// A supplied `ncmin` selects the cloud gate for this cell. Ice uses the
/// oracle's default scalar NCMIN independently of this per-cell cloud gate.
pub fn apply_dsd_number_limiters<'g>(
    state: Layer<'g>,
    density: Var<'g>,
    ncmin: Option<Var<'g>>,
    params: &CleanupParams,
) -> Layer<'g> {
    let mut nr = limited_number(
        state.qr,
        state.nr,
        density,
        PIDNR,
        LAMDAR_MIN,
        LAMDAR_MAX,
        params.qcrmin,
        NRMIN,
    );
    let cloud_min = ncmin.unwrap_or_else(|| state.nc.constant(NCMIN));
    let mut nc = if state.nc.value() >= cloud_min.value() {
        limited_number(
            state.qc,
            state.nc,
            density,
            PIDNC,
            LAMDAC_MIN,
            LAMDAC_MAX,
            params.qmin,
            0.0,
        )
    } else {
        state.nc
    };
    let ni = limited_number(
        state.qi,
        state.ni,
        density,
        PIDNI,
        LAMDAI_MIN,
        LAMDAI_MAX,
        params.qmin,
        NCMIN,
    );
    if nr.value() > nr.constant(NRMAX).value() {
        nr = density * state.qr * LAMDAR_MAX.powf(3.0) / PIDNR;
    }
    if nc.value() > nc.constant(NCMAX).value() {
        nc = density * state.qc * LAMDAC_MAX.powf(3.0) / PIDNC;
    }
    Layer {
        nr,
        nc,
        ni,
        ..state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::{Precision, Tape};

    fn layer<'g>(t: &'g Tape) -> Layer<'g> {
        Layer {
            t: t.input(260.0),
            qv: t.input(0.01),
            qc: t.input(0.0001),
            qr: t.input(0.0001),
            qi: t.input(0.0002),
            qs: t.input(0.00001),
            qg: t.input(0.0),
            nccn: t.input(2e8),
            nc: t.input(1000.0),
            ni: t.input(1000.0),
            nr: t.input(1e8),
            bg: t.input(3e-8),
        }
    }

    #[test]
    fn transfers_mass_and_number_on_active_reclassification_branches() {
        let tape = Tape::new(Precision::F64);
        let state = layer(&tape);
        let p = CleanupParams::default();
        let ice = reclassify_large_ice_to_snow(state, tape.input(1.0), &p);
        assert_eq!(ice.qi.value(), 0.0);
        assert_eq!(ice.ni.value(), 0.0);
        assert!((ice.qs.value() - 0.00021).abs() < 1e-18);
        let rain = reclassify_small_rain_to_cloud(ice, tape.input(1.0), &p);
        assert_eq!(rain.qr.value(), 0.0);
        assert_eq!(rain.nr.value(), 0.0);
        assert_eq!(rain.nc.value(), 100001000.0);
        assert!((rain.qc.value() - 0.0002).abs() < 1e-18);
        assert_eq!(rain.nccn.value(), state.nccn.value());
        let forward = tape.jvp(&[(state.qi, 1.0)], &[ice.qs, ice.qi]).unwrap();
        assert_eq!(forward, [1.0, 0.0]);
        let reverse = tape.vjp(&[(rain.qc, 1.0)], &[state.qr, state.qc]).unwrap();
        assert_eq!(reverse, [1.0, 1.0]);
    }

    #[test]
    fn f32_reclassification_matches_oracle_state_bits() {
        let tape = Tape::new(Precision::F32);
        let state = layer(&tape);
        let p = CleanupParams::default();
        let ice = reclassify_large_ice_to_snow(state, tape.input(1.0), &p);
        let rain = reclassify_small_rain_to_cloud(ice, tape.input(1.0), &p);
        let output = [
            rain.t, rain.qv, rain.qc, rain.qr, rain.qi, rain.qs, rain.qg, rain.nc, rain.ni,
            rain.nr, rain.bg,
        ]
        .map(|x| (x.value() as f32).to_bits());
        assert_eq!(
            output,
            [
                0x43820000, 0x3c23d70a, 0x3951b717, 0, 0, 0x395c3372, 0, 0x4cbebc9d, 0, 0,
                0x3300d959
            ]
        );
    }

    #[test]
    fn cleanup_removes_paired_moments_and_preserves_ccn_and_volume() {
        let tape = Tape::new(Precision::F64);
        let state = Layer {
            qc: tape.input(1e-16),
            qi: tape.input(1e-16),
            qr: tape.input(1e-10),
            qs: tape.input(1e-10),
            qg: tape.input(1e-10),
            ..layer(&tape)
        };
        let cleaned = apply_threshold_cleanup(state, &CleanupParams::default());
        for x in [
            cleaned.qc, cleaned.nc, cleaned.qi, cleaned.ni, cleaned.qr, cleaned.nr, cleaned.qs,
            cleaned.qg,
        ] {
            assert_eq!(x.value(), 0.0);
        }
        assert_eq!(cleaned.bg.value(), state.bg.value());
        assert_eq!(cleaned.nccn.value(), state.nccn.value());
    }

    #[test]
    fn ice_gate_remains_scalar_when_cloud_minimum_is_overridden() {
        let tape = Tape::new(Precision::F64);
        let state = Layer {
            qi: tape.input(0.001),
            ni: tape.input(0.005),
            ..layer(&tape)
        };
        let result = apply_dsd_number_limiters(
            state,
            tape.input(1.0),
            Some(tape.input(0.0001)),
            &CleanupParams::default(),
        );
        assert_eq!(result.ni.value(), state.ni.value());
        let between = Layer {
            ni: tape.input(5.0),
            ..state
        };
        let result = apply_dsd_number_limiters(
            between,
            tape.input(1.0),
            Some(tape.input(10.0)),
            &CleanupParams::default(),
        );
        assert!((result.ni.value() - 476582.018095792).abs() < 1e-9);
    }

    #[test]
    fn f32_number_caps_match_oracle_bits() {
        let tape = Tape::new(Precision::F32);
        let p = CleanupParams::default();
        let state = Layer {
            qc: tape.input(0.002),
            qi: tape.input(0.001),
            qr: tape.input(0.0),
            nc: tape.input(2e15),
            ni: tape.input(1e14),
            nr: tape.input(0.0),
            ..layer(&tape)
        };
        let result = apply_dsd_number_limiters(state, tape.input(1.0), Some(tape.input(10.0)), &p);
        assert_eq!((result.nc.value() as f32).to_bits(), 0x52de563e);
        assert_eq!((result.ni.value() as f32).to_bits(), 0x545f653f);
        assert_eq!((result.nr.value() as f32).to_bits(), 0);
    }

    #[test]
    fn per_cell_cloud_minimum_and_number_caps_match_oracle() {
        let tape = Tape::new(Precision::F64);
        let p = CleanupParams::default();
        let state = Layer {
            t: tape.input(280.0),
            qc: tape.input(0.001),
            qr: tape.input(0.001),
            qi: tape.input(0.001),
            nc: tape.input(9.0),
            nr: tape.input(1000.0),
            ni: tape.input(1e12),
            ..layer(&tape)
        };
        let limited = apply_dsd_number_limiters(state, tape.input(1.0), Some(tape.input(10.0)), &p);
        assert_eq!(limited.nc.value(), 9.0);
        assert_eq!(limited.ni.value(), 1e12);
        assert_eq!(limited.nr.value(), 1000.0);

        let huge = Layer {
            nc: tape.input(2e15),
            nr: tape.input(0.0),
            ni: tape.input(1e14),
            qc: tape.input(0.002),
            qr: tape.input(0.0),
            ..state
        };
        let result = apply_dsd_number_limiters(huge, tape.input(1.0), Some(tape.input(10.0)), &p);
        assert!((result.nc.value() - 477464792508.5588).abs() < 1e-3);
        assert!((result.ni.value() - 3837905441451.3438).abs() < 1e-2);
    }
}
