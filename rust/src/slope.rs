//! KDM rain, snow, graupel and ice size and terminal-speed diagnostics.
//!
//! This scalar port follows the oracle's branch-local f64 DA map. The native
//! operational f32 path promotes selected intermediate slopes and fall speeds
//! to f64; a single-precision tape cannot represent that mixed-precision
//! sequence, so f32 results are not certified as operational parity.

use crate::autodiff::{Precision, Var};

const FLOOR: f64 = 1.0e-30;
const EPS: f64 = 1.0e-15;
const QCRMIN: f64 = 1.0e-9;
const NRMIN: f64 = 0.01;

#[derive(Clone, Copy, Debug)]
pub struct SlopeParams {
    pub pidnr: f64,
    pub pidn0s: f64,
    pub pidni: f64,
    pub pvtr: f64,
    pub pvtrn: f64,
    pub pvts: f64,
    pub pvti: f64,
    pub pvtin: f64,
}

impl Default for SlopeParams {
    fn default() -> Self {
        Self {
            pidnr: 12566.37109375,
            pidn0s: 628318592.0,
            pidni: 1570.79638671875,
            pvtr: 3003.540771484375,
            pvtrn: 1411.4376220703125,
            pvts: 20.071285247802734,
            pvti: 10840.0,
            pvtin: 2710.0,
        }
    }
}

/// Individual inverse-slope powers and terminal velocities.
#[derive(Clone, Copy)]
pub struct SpeciesSlope<'g> {
    pub inverse_slope: Var<'g>,
    pub slope_b: Var<'g>,
    pub slope_mu: Var<'g>,
    pub slope_d: Var<'g>,
    pub slope2: Var<'g>,
    pub slope3: Var<'g>,
    pub mass_velocity: Var<'g>,
    /// The legacy rain/ice number velocity is unconditional, even for q=0.
    pub number_velocity: Option<Var<'g>>,
}

#[derive(Clone, Copy)]
pub struct SlopeInputs<'g> {
    pub qr: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub qi: Var<'g>,
    pub nr: Var<'g>,
    pub ni: Var<'g>,
    pub density: Var<'g>,
    pub density_factor: Var<'g>,
    pub temperature: Var<'g>,
    pub pidn0g: Var<'g>,
    pub pvtg: Var<'g>,
    pub bvtg: Var<'g>,
    pub rslopegbmax: Var<'g>,
}

#[derive(Clone, Copy)]
pub struct SlopeOutputs<'g> {
    pub rain: SpeciesSlope<'g>,
    pub snow: SpeciesSlope<'g>,
    pub graupel: SpeciesSlope<'g>,
    pub ice: SpeciesSlope<'g>,
    pub n0sfac: Var<'g>,
    /// Fall speeds for cold rates before sedimentation's zero-water gates.
    pub cold_velocity_rain: Var<'g>,
    pub cold_velocity_snow: Var<'g>,
    pub cold_velocity_graupel: Var<'g>,
    pub cold_velocity_ice: Var<'g>,
}

fn rounded(value: f64, precision: Precision) -> f64 {
    match precision {
        Precision::F32 => (value as f32) as f64,
        Precision::F64 => value,
    }
}

fn lambda(ratio: Var<'_>, exponent: f64) -> Var<'_> {
    let reciprocal = (1.0_f32 / exponent as f32) as f64;
    (ratio.maxf(FLOOR).ln() * reciprocal).exp()
}

fn inactive_slope<'g>(
    reference: Var<'g>,
    inverse: f64,
    exponent: f64,
    mu: f64,
) -> (Var<'g>, Var<'g>, Var<'g>, Var<'g>, Var<'g>, Var<'g>) {
    // kdm6init stores these fallback powers in f32 even in the DA map.
    let s = inverse as f32;
    let b = s.powf(exponent as f32);
    let m = if mu == 0.0 { 1.0 } else { s.powf(mu as f32) };
    let d = s.powf(3.0);
    let s2 = s * s;
    let s3 = s2 * s;
    (
        reference.constant(s as f64),
        reference.constant(b as f64),
        reference.constant(m as f64),
        reference.constant(d as f64),
        reference.constant(s2 as f64),
        reference.constant(s3 as f64),
    )
}

fn active_slope<'g>(
    s: Var<'g>,
    b: Var<'g>,
    mu: f64,
) -> (Var<'g>, Var<'g>, Var<'g>, Var<'g>, Var<'g>, Var<'g>) {
    let x = s.maxf(EPS);
    (s, x.pow(b), x.powf(mu), x.powf(3.0), s * s, s * s * s)
}

/// Diagnose all four species for one native cell, preserving separate gates.
pub fn diagnose<'g>(x: SlopeInputs<'g>, p: &SlopeParams) -> SlopeOutputs<'g> {
    let limit = rounded(QCRMIN, x.qr.precision());
    let inv_r = (1.0_f32 / 35000.0_f32) as f64;
    let inv_s = (1.0_f32 / 180000.0_f32) as f64;
    let inv_g = inv_s;
    let inv_i = (1.0_f32 / 1820000.0_f32) as f64;
    let n0 = ((273.15 - x.temperature) * 0.12).exp().clamp(1.0, 50000.0);
    let n0 = if n0.value().is_finite() {
        n0
    } else {
        x.temperature.constant(1.0)
    };

    let rain_off = x.qr.value() <= limit
        || x.nr.value() <= rounded(NRMIN, x.nr.precision())
        || x.density.value() <= 0.0;
    let (r, rb, rm, rd, r2, r3) = if rain_off {
        inactive_slope(x.qr, inv_r, 0.8, 1.0)
    } else {
        let slope =
            (1.0 / lambda(p.pidnr * x.nr / (x.qr * x.density).maxf(FLOOR), 3.0)).minf(1.0e-3);
        active_slope(slope, x.qr.constant(0.8), 1.0)
    };
    let cold_rain = p.pvtr * rb * x.density_factor;
    let rain_mass = if x.qr.value() <= 0.0 {
        x.qr.constant(0.0)
    } else {
        cold_rain
    };
    let rain_number = p.pvtrn * rb * x.density_factor;

    let (s, sb, sm, sd, s2, s3) = if x.qs.value() <= rounded(QCRMIN, x.qs.precision()) {
        inactive_slope(x.qs, inv_s, 0.41, 0.0)
    } else {
        let slope = 1.0 / lambda(p.pidn0s * n0 / (x.qs * x.density).maxf(FLOOR), 4.0);
        active_slope(slope, x.qs.constant(0.41), 0.0)
    };
    let cold_snow = p.pvts * sb * x.density_factor;
    let snow_mass = if x.qs.value() <= 0.0 {
        x.qs.constant(0.0)
    } else {
        cold_snow
    };

    let (g, gb, gm, gd, g2, g3) = if x.qg.value() <= rounded(QCRMIN, x.qg.precision()) {
        let (s, _, m, d, s2, s3) = inactive_slope(x.qg, inv_g, 0.0, 0.0);
        (s, x.rslopegbmax, m, d, s2, s3)
    } else {
        let slope = 1.0 / lambda(x.pidn0g / (x.qg * x.density).maxf(FLOOR), 4.0);
        active_slope(slope, x.bvtg, 0.0)
    };
    let cold_graupel = x.pvtg * gb * x.density_factor;
    let graupel_mass = if x.qg.value() <= 0.0 {
        x.qg.constant(0.0)
    } else {
        cold_graupel
    };

    let (i, ib, im, id, i2, i3) = if x.qi.value() <= rounded(EPS, x.qi.precision()) {
        inactive_slope(x.qi, inv_i, 1.0, 0.0)
    } else {
        let slope = (1.0 / lambda(p.pidni * x.ni / (x.qi * x.density).maxf(FLOOR), 3.0))
            .clamp(1.0 / 1820000.0, 1.0 / 9080.0);
        active_slope(slope, x.qi.constant(1.0), 0.0)
    };
    let cold_ice = p.pvti * ib * x.density_factor;
    let ice_mass = if x.qi.value() <= 0.0 {
        x.qi.constant(0.0)
    } else {
        cold_ice
    };
    let ice_number = p.pvtin * ib * x.density_factor;
    SlopeOutputs {
        rain: SpeciesSlope {
            inverse_slope: r,
            slope_b: rb,
            slope_mu: rm,
            slope_d: rd,
            slope2: r2,
            slope3: r3,
            mass_velocity: rain_mass,
            number_velocity: Some(rain_number),
        },
        snow: SpeciesSlope {
            inverse_slope: s,
            slope_b: sb,
            slope_mu: sm,
            slope_d: sd,
            slope2: s2,
            slope3: s3,
            mass_velocity: snow_mass,
            number_velocity: None,
        },
        graupel: SpeciesSlope {
            inverse_slope: g,
            slope_b: gb,
            slope_mu: gm,
            slope_d: gd,
            slope2: g2,
            slope3: g3,
            mass_velocity: graupel_mass,
            number_velocity: None,
        },
        ice: SpeciesSlope {
            inverse_slope: i,
            slope_b: ib,
            slope_mu: im,
            slope_d: id,
            slope2: i2,
            slope3: i3,
            mass_velocity: ice_mass,
            number_velocity: Some(ice_number),
        },
        n0sfac: n0,
        cold_velocity_rain: cold_rain,
        cold_velocity_snow: cold_snow,
        cold_velocity_graupel: cold_graupel,
        cold_velocity_ice: cold_ice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Tape;
    fn close(a: f64, b: f64) {
        assert!(
            (a - b).abs() <= 1.0e-12 * b.abs().max(1.0e-30),
            "{a} != {b}"
        );
    }
    fn inputs(t: &Tape, water: f64) -> SlopeInputs<'_> {
        SlopeInputs {
            qr: t.input(water),
            qs: t.constant(2.0e-4),
            qg: t.constant(3.0e-4),
            qi: t.constant(4.0e-5),
            nr: t.constant(1.0e5),
            ni: t.constant(1.0e4),
            density: t.constant(1.1),
            density_factor: t.constant(1.05),
            temperature: t.constant(268.0),
            pidn0g: t.constant(3.0e8),
            pvtg: t.constant(80.0),
            bvtg: t.constant(0.7),
            rslopegbmax: t.constant(0.001),
        }
    }
    #[test]
    fn oracle_four_species_values() {
        let tape = Tape::new(Precision::F64);
        let out = diagnose(inputs(&tape, 1.0e-4), &SlopeParams::default());
        for (a, b) in [
            (out.rain.mass_velocity.value(), 1.0392933333962953),
            (out.snow.mass_velocity.value(), 1.04601757639043),
            (out.graupel.mass_velocity.value(), 0.6784580596347738),
            (out.ice.mass_velocity.value(), 1.2535242290748898),
            (
                out.rain.number_velocity.unwrap().value(),
                0.4883894785278518,
            ),
            (
                out.ice.number_velocity.unwrap().value(),
                0.31338105726872245,
            ),
            (out.n0sfac.value(), 1.855213901141396),
        ] {
            close(a, b);
        }
    }
    #[test]
    fn zero_mass_keeps_legacy_unconditional_number_velocity() {
        let tape = Tape::new(Precision::F64);
        let mut x = inputs(&tape, 0.0);
        x.qs = tape.constant(0.0);
        x.qg = tape.constant(0.0);
        x.qi = tape.constant(0.0);
        x.temperature = tape.constant(280.0);
        let out = diagnose(x, &SlopeParams::default());
        for v in [
            out.rain.mass_velocity,
            out.snow.mass_velocity,
            out.graupel.mass_velocity,
            out.ice.mass_velocity,
        ] {
            assert_eq!(v.value(), 0.0);
        }
        close(
            out.rain.number_velocity.unwrap().value(),
            0.34323890433778653,
        );
        close(
            out.ice.number_velocity.unwrap().value(),
            0.001563461491855378,
        );
        assert_eq!(out.n0sfac.value(), 1.0);
    }
    #[test]
    fn rain_velocity_jvp_matches_directional_difference() {
        let p = SlopeParams::default();
        let tape = Tape::new(Precision::F64);
        let x = inputs(&tape, 1.0e-4);
        let q = x.qr;
        let y = diagnose(x, &p).rain.mass_velocity;
        let j = tape.jvp(&[(q, 1.0)], &[y]).unwrap()[0];
        let evaluate = |v| {
            let t = Tape::new(Precision::F64);
            diagnose(inputs(&t, v), &p).rain.mass_velocity.value()
        };
        let h = 1.0e-9;
        let fd = (evaluate(1.0e-4 + h) - evaluate(1.0e-4 - h)) / (2.0 * h);
        assert!((j - fd).abs() < 1.0e-7 * fd.abs());
    }
}
