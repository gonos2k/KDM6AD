//! Cloud droplet and species size-distribution diagnostics.
//!
//! Inputs follow the KDM volume-number convention: water mixing ratios are
//! kg/kg, number concentrations are m^-3, and density is kg/m^3. Returned
//! inverse slopes and mean diameters are in metres. Branch derivatives apply
//! only to the executed branch and do not establish physical conservation.

use crate::autodiff::{Precision, Var};

const DOMAIN_FLOOR: f64 = 1.0e-30;
const CLOUD_GATE: f64 = 1.0e-15;

#[derive(Clone, Copy, Debug)]
pub struct CloudDsdParams {
    pub pidnc: f64,
    pub dmc: f64,
    pub lamdacmax: f64,
    pub lamdacmin: f64,
    pub g3pmc: f64,
    pub g6pmc: f64,
    pub g4pmr_over_g1pmr: f64,
    pub qc0: f64,
    pub qc1: f64,
}

impl CloudDsdParams {
    /// Construct the kdm6init constants using the supplied reference density.
    pub fn with_reference_density(den0: f64) -> Self {
        // Fortran kdm6init uses REAL(4) left-to-right arithmetic for qc0/1.
        let qc_pre = (((4.0_f32 / 3.0) * std::f32::consts::PI) * 1000.0) * (0.8e-5_f32).powf(3.0);
        let den0 = den0 as f32;
        Self {
            pidnc: 523.5988159179688,
            dmc: 3.0,
            lamdacmax: 5.0e5,
            lamdacmin: 1.2e4,
            g3pmc: 1.0,
            g6pmc: 2.0,
            g4pmr_over_g1pmr: 24.0,
            qc0: ((qc_pre * 5.0e7_f32) / den0) as f64,
            qc1: ((qc_pre * 5.0e8_f32) / den0) as f64,
        }
    }
}

impl Default for CloudDsdParams {
    fn default() -> Self {
        Self::with_reference_density(1.28)
    }
}

fn rounded_scalar(value: f64, precision: Precision) -> f64 {
    match precision {
        Precision::F32 => (value as f32) as f64,
        Precision::F64 => value,
    }
}

/// Active cloud inverse slope; inactive clouds use `1/lamdacmax`.
/// The active value is intentionally not clamped to the species bounds.
pub fn cloud_slope<'g>(
    qc: Var<'g>,
    nc: Var<'g>,
    den: Var<'g>,
    ncmin: f64,
    p: &CloudDsdParams,
) -> Var<'g> {
    if qc.value() <= rounded_scalar(CLOUD_GATE, qc.precision())
        || nc.value() <= rounded_scalar(ncmin, nc.precision())
    {
        return qc.constant(1.0 / p.lamdacmax);
    }
    let inverse_dmc = (1.0_f32 / p.dmc as f32) as f64;
    let ratio = (p.pidnc * nc / (qc * den).maxf(DOMAIN_FLOOR)).maxf(DOMAIN_FLOOR);
    1.0 / (ratio.ln() * inverse_dmc).exp()
}

/// Rain or ice inverse slope with the source's slope bounds.
pub fn species_slope<'g>(
    q: Var<'g>,
    n: Var<'g>,
    den: Var<'g>,
    pidn: f64,
    dm: f64,
    lamdamax: f64,
    lamdamin: f64,
) -> Var<'g> {
    let inverse_dm = (1.0_f32 / dm as f32) as f64;
    let ratio = (pidn * n / (q * den).maxf(DOMAIN_FLOOR)).maxf(DOMAIN_FLOOR);
    let inverse_slope = 1.0 / (ratio.ln() * inverse_dm).exp();
    inverse_slope.clamp(1.0 / lamdamax, 1.0 / lamdamin)
}

pub fn mean_cloud_diameter<'g>(slope: Var<'g>, p: &CloudDsdParams) -> Var<'g> {
    slope * p.g3pmc.powf(1.0 / 3.0)
}

pub fn mean_rain_diameter<'g>(slope: Var<'g>, p: &CloudDsdParams) -> Var<'g> {
    let factor = match slope.precision() {
        Precision::F32 => (p.g4pmr_over_g1pmr as f32).powf(0.3333333_f32) as f64,
        Precision::F64 => p.g4pmr_over_g1pmr.powf(0.3333333),
    };
    slope * factor
}

pub fn cloud_sigma<'g>(slope: Var<'g>, p: &CloudDsdParams) -> Var<'g> {
    let variance = (p.g6pmc - p.g3pmc * p.g3pmc).max(DOMAIN_FLOOR);
    slope * variance.powf(1.0 / 6.0)
}

/// Return `(lencon, lenconcr)` using the source's sequential operations.
pub fn collection_threshold<'g>(
    qc: Var<'g>,
    den: Var<'g>,
    diameter: Var<'g>,
    sigma: Var<'g>,
    qcrmin: f64,
) -> (Var<'g>, Var<'g>) {
    let sigma3 = sigma * sigma * sigma;
    let factor = (1.0e20 / 16.0) * diameter * sigma3 - 0.4;
    let lencon = 2.7e-2 * den * qc * factor;
    (lencon, (1.2 * lencon).maxf(qcrmin))
}

/// Sea uses the smaller qc0 threshold; land uses qc1.
pub fn critical_cloud_water<'g>(reference: Var<'g>, sea: bool, p: &CloudDsdParams) -> Var<'g> {
    reference.constant(if sea { p.qc0 } else { p.qc1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Tape;

    fn close(actual: f64, expected: f64, rtol: f64) {
        assert!(
            (actual - expected).abs() <= rtol * expected.abs().max(1.0e-30),
            "{actual} differs from {expected}"
        );
    }

    #[test]
    fn oracle_values_and_branch_local_gradient() {
        let p = CloudDsdParams::default();
        close(p.qc0, 8.37758052512072e-05, 1.0e-7);
        close(p.qc1, 0.0008377580670639873, 1.0e-7);
        for (precision, expected, grad, tolerance) in [
            (
                Precision::F32,
                1.3184404451749288e-05,
                0.04394801706075668,
                2.0e-6,
            ),
            (
                Precision::F64,
                1.3184410547491674e-05,
                0.04394803646805909,
                1.0e-12,
            ),
        ] {
            let tape = Tape::new(precision);
            let q = tape.input(1.0e-4);
            let n = tape.input(1.0e8);
            let den = tape.constant(1.2);
            let slope = cloud_slope(q, n, den, 0.01, &p);
            close(slope.value(), expected, tolerance);
            close(tape.jvp(&[(q, 1.0)], &[slope]).unwrap()[0], grad, tolerance);
            let inactive = cloud_slope(tape.input(0.0), n, den, 0.01, &p);
            close(inactive.value(), 2.0e-6, 1.0e-7);
            let gated = cloud_slope(q, tape.input(0.01), den, 0.01, &p);
            close(gated.value(), 2.0e-6, 1.0e-7);
        }
    }

    #[test]
    fn species_bounds_and_cloud_active_is_unclamped() {
        let tape = Tape::new(Precision::F64);
        let p = CloudDsdParams::default();
        let q = tape.input(1.0e-3);
        let n = tape.input(0.1);
        let den = tape.constant(1.2);
        let unbounded = cloud_slope(q, n, den, 0.01, &p);
        let bounded = species_slope(q, n, den, p.pidnc, p.dmc, p.lamdacmax, p.lamdacmin);
        assert!(unbounded.value() > 1.0 / p.lamdacmin);
        close(bounded.value(), 1.0 / p.lamdacmin, 1.0e-14);
        let inactive = species_slope(
            tape.constant(0.),
            n,
            den,
            p.pidnc,
            p.dmc,
            p.lamdacmax,
            p.lamdacmin,
        );
        close(inactive.value(), 1.0 / p.lamdacmax, 1.0e-14);
    }

    #[test]
    fn mean_width_and_threshold_match_oracle() {
        let tape = Tape::new(Precision::F64);
        let p = CloudDsdParams::default();
        let slope = tape.constant(1.3184410547491674e-05);
        let diameter = mean_cloud_diameter(slope, &p);
        let sigma = cloud_sigma(slope, &p);
        let rain = mean_rain_diameter(slope, &p);
        close(diameter.value(), slope.value(), 1.0e-14);
        close(sigma.value(), slope.value(), 1.0e-14);
        close(rain.value(), 3.803041686e-05, 1.0e-7);
        let (lencon, critical) = collection_threshold(
            tape.constant(1.0e-4),
            tape.constant(1.2),
            diameter,
            sigma,
            1.0e-9,
        );
        close(lencon.value(), -6.841176872383646e-07, 1.0e-12);
        close(critical.value(), 1.0e-9, 1.0e-14);
        assert!(
            critical_cloud_water(slope, false, &p).value()
                > critical_cloud_water(slope, true, &p).value()
        );
    }

    #[test]
    fn threshold_and_inactive_cloud_have_expected_branch_derivatives() {
        let tape = Tape::new(Precision::F64);
        let p = CloudDsdParams::default();
        let q = tape.input(0.0);
        let n = tape.input(1.0e8);
        let density = tape.input(1.2);
        let inactive = cloud_slope(q, n, density, 0.01, &p);
        assert_eq!(
            tape.vjp(&[(inactive, 1.0)], &[q, n, density]).unwrap(),
            vec![0.0; 3]
        );

        let cloud = tape.input(1.0e-4);
        let size = tape.input(1.0e-4);
        let (raw, critical) = collection_threshold(cloud, density, size, size, 1.0e-9);
        assert!(raw.value() > 0.0 && critical.value() > 1.0e-9);
        let tangent = tape
            .jvp(&[(cloud, 0.3), (size, -1.0e-5)], &[critical])
            .unwrap()[0];
        let adjoint = tape.vjp(&[(critical, 1.0)], &[cloud, size]).unwrap();
        close(tangent, 0.3 * adjoint[0] - 1.0e-5 * adjoint[1], 1.0e-13);
    }
}
