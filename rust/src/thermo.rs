//! Scalar thermodynamic diagnostics for the native differentiable KDM port.
//!
//! This follows `oracle/kdm6/thermo.py` on the active scalar branch. The
//! default Goff–Gratch coefficients are initialized with the same stepwise
//! binary32 arithmetic as the existing oracle. Layer and batch iteration is
//! the caller's responsibility.

use crate::autodiff::Var;

/// Thermodynamic constants used by the KDM diagnostic expressions.
#[derive(Clone, Copy, Debug)]
pub struct ThermoParams {
    pub cpd: f64,
    pub cpv: f64,
    pub cliq: f64,
    pub cice: f64,
    pub rv: f64,
    pub rd: f64,
    pub t0c: f64,
    pub ttp: f64,
    pub xlv0: f64,
    pub xls: f64,
    pub xa: f64,
    pub xb: f64,
    pub xai: f64,
    pub xbi: f64,
    pub psat: f64,
    pub ep2: f64,
    pub den0: f64,
    pub qmin: f64,
}

impl Default for ThermoParams {
    fn default() -> Self {
        // Each operand and intermediate is rounded to binary32 before widening,
        // matching default_thermo_params rather than a single final cast.
        let cpv = 1846.4_f32;
        let cliq = 4190.0_f32;
        let cice = 2106.0_f32;
        let rv = 461.6_f32;
        let ttp = (273.15_f64 + 0.01) as f32;
        let xa = -(cpv - cliq) / rv;
        let xb = xa + 2.5e6_f32 / (rv * ttp);
        let xai = -(cpv - cice) / rv;
        let xbi = xai + 2.85e6_f32 / (rv * ttp);
        Self {
            cpd: 1004.5,
            cpv: 1846.4,
            cliq: 4190.0,
            cice: 2106.0,
            rv: 461.6,
            rd: 287.0,
            t0c: 273.15,
            ttp: 273.15 + 0.01,
            xlv0: 2.5e6,
            xls: 2.85e6,
            xa: xa as f64,
            xb: xb as f64,
            xai: xai as f64,
            xbi: xbi as f64,
            psat: 610.78,
            ep2: 287.0 / 461.6,
            den0: 1.28,
            qmin: 1.0e-15,
        }
    }
}

/// Moist heat capacity in J kg⁻¹ K⁻¹.
pub fn compute_cpm<'g>(q: Var<'g>, p: &ThermoParams) -> Var<'g> {
    let q_safe = q.clamp(p.qmin, f64::INFINITY);
    p.cpd * (1.0 - q_safe) + q_safe * p.cpv
}

/// Temperature-dependent latent heat of vaporization in J kg⁻¹.
pub fn compute_xl<'g>(t: Var<'g>, p: &ThermoParams) -> Var<'g> {
    p.xlv0 - (p.cliq - p.cpv) * (t - p.t0c)
}

/// Raw supercooling, without a temperature clamp.
pub fn compute_supcol<'g>(t: Var<'g>, p: &ThermoParams) -> Var<'g> {
    p.t0c - t
}

/// Saturation mixing ratio over liquid water.
pub fn compute_qs_water<'g>(t: Var<'g>, pressure: Var<'g>, p: &ThermoParams) -> Var<'g> {
    let tr = (1.0 / t.clamp(1.0, f64::INFINITY)) * p.ttp;
    let es = p.psat * (tr.ln() * p.xa).exp() * (p.xb * (1.0 - tr)).exp();
    let es = es.min(0.99 * pressure);
    let qs = p.ep2 * es / (pressure - es).clamp(p.qmin, f64::INFINITY);
    qs.clamp(p.qmin, f64::INFINITY)
}

/// Saturation mixing ratio over ice below the triple point, liquid otherwise.
/// The tape follows the active branch at the evaluated temperature.
pub fn compute_qs_ice<'g>(t: Var<'g>, pressure: Var<'g>, p: &ThermoParams) -> Var<'g> {
    let tr = (1.0 / t.clamp(1.0, f64::INFINITY)) * p.ttp;
    let (a, b) = if t.value() < t.constant(p.ttp).value() {
        (p.xai, p.xbi)
    } else {
        (p.xa, p.xb)
    };
    let es = p.psat * (tr.ln() * a).exp() * (b * (1.0 - tr)).exp();
    let es = es.min(0.99 * pressure);
    let qs = p.ep2 * es / (pressure - es).clamp(p.qmin, f64::INFINITY);
    qs.clamp(p.qmin, f64::INFINITY)
}

/// Diffusion factor used by the deposition and evaporation processes.
pub fn compute_diffac<'g>(
    xl: Var<'g>,
    pressure: Var<'g>,
    t: Var<'g>,
    density: Var<'g>,
    qs: Var<'g>,
    p: &ThermoParams,
) -> Var<'g> {
    let t_safe = t.clamp(1.0, f64::INFINITY);
    let viscosity = 1.496e-6 * (t_safe * t_safe.sqrt())
        / (t_safe + 120.0)
        / density.clamp(p.qmin, f64::INFINITY);
    let conductivity = 1.414e3 * viscosity * density;
    let diffusivity = 8.794e-5 * (t_safe.ln() * 1.81).exp() / pressure.clamp(p.qmin, f64::INFINITY);
    let first = density * xl * xl / (conductivity * p.rv * t_safe * t_safe);
    let second = 1.0 / (qs.clamp(p.qmin, f64::INFINITY) * diffusivity);
    first + second
}

/// Relative humidity with the oracle's lower bounds.
pub fn compute_rh<'g>(q: Var<'g>, qs: Var<'g>, p: &ThermoParams) -> Var<'g> {
    (q / qs.clamp(p.qmin, f64::INFINITY)).clamp(p.qmin, f64::INFINITY)
}

/// Supersaturation relative to liquid-water saturation.
pub fn compute_supsat<'g>(q: Var<'g>, qs: Var<'g>, p: &ThermoParams) -> Var<'g> {
    q.maxf(p.qmin) - qs
}

/// Density fall-speed factor, preserving the oracle's reciprocal/multiply order.
pub fn compute_denfac<'g>(density: Var<'g>, p: &ThermoParams) -> Var<'g> {
    ((1.0 / density.clamp(p.qmin, f64::INFINITY)) * p.den0).sqrt()
}

/// Ventilation factor. Pressure and viscosity follow the oracle's domains.
pub fn compute_work2_venfac<'g>(
    pressure: Var<'g>,
    t: Var<'g>,
    density: Var<'g>,
    p: &ThermoParams,
) -> Var<'g> {
    let t_safe = t.clamp(1.0, f64::INFINITY);
    let diffusivity = 8.794e-5 * (t_safe.ln() * 1.81).exp() / pressure;
    let viscosity = 1.496e-6 * (t_safe * t_safe.sqrt()) / (t_safe + 120.0) / density;
    ((viscosity / diffusivity).ln() * 0.3333333).exp() / viscosity.sqrt()
        * (p.den0 / density.clamp(p.qmin, f64::INFINITY))
            .sqrt()
            .sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::{Precision, Tape};

    #[test]
    fn oracle_reference_values_and_triple_point_branch() {
        let p = ThermoParams::default();
        assert_eq!(p.xa, 5.077123165130615);
        assert_eq!(p.xb, 24.90412712097168);
        assert_eq!(p.xai, 0.5623916387557983);
        assert_eq!(p.xbi, 23.165176391601562);
        let tape = Tape::new(Precision::F64);
        let t = tape.input(260.0);
        let pressure = tape.input(100000.0);
        let water = compute_qs_water(t, pressure, &p).value();
        let ice = compute_qs_ice(t, pressure, &p).value();
        assert!((water - 0.001386432607454472).abs() < 1e-15);
        assert!((ice - 0.0012111260614994063).abs() < 1e-15);
        let triple = tape.input(p.ttp);
        assert_eq!(
            compute_qs_ice(triple, pressure, &p).value(),
            compute_qs_water(triple, pressure, &p).value()
        );
        let warmer = tape.input(280.0);
        assert!((compute_xl(warmer, &p).value() - 2483946.34).abs() < 1e-9);
    }

    #[test]
    fn f32_triple_point_comparison_uses_rounded_parameter() {
        let p = ThermoParams {
            ttp: 273.15_f32 as f64 + 1e-7,
            ..ThermoParams::default()
        };
        let tape = Tape::new(Precision::F32);
        let t = tape.input(p.ttp);
        let pressure = tape.input(100000.0);
        assert!(t.value() < p.ttp);
        assert_eq!(
            compute_qs_ice(t, pressure, &p).value(),
            compute_qs_water(t, pressure, &p).value()
        );
    }

    #[test]
    fn water_saturation_jvp_and_vjp_match_centered_difference() {
        let p = ThermoParams::default();
        let tape = Tape::new(Precision::F64);
        let t = tape.input(280.0);
        let pressure = tape.input(90000.0);
        let value = compute_qs_water(t, pressure, &p);
        let direction = tape.jvp(&[(t, 0.25), (pressure, -10.0)], &[value]).unwrap()[0];
        let adjoint = tape.vjp(&[(value, 1.0)], &[t, pressure]).unwrap();
        assert!((direction - (0.25 * adjoint[0] - 10.0 * adjoint[1])).abs() < 1e-15);
        let h = 1e-4;
        let test = |sign: f64| {
            let temporary = Tape::new(Precision::F64);
            compute_qs_water(
                temporary.input(280.0 + sign * h * 0.25),
                temporary.input(90000.0 - sign * h * 10.0),
                &p,
            )
            .value()
        };
        let finite_difference = (test(1.0) - test(-1.0)) / (2.0 * h);
        assert!((direction - finite_difference).abs() < 1e-11);
    }
}
