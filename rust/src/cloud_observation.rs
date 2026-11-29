//! Native-column optical inputs for RTTOV AMI VIS/IR.
//!
//! These fields follow the LC05 observation bridge. The cloud fraction is a
//! fixed gate for each evaluation, while content and effective diameter
//! retain their branch-local derivatives.

use crate::autodiff::{Tape, Var};
use crate::cloud_dsd::{cloud_slope, species_slope, CloudDsdParams};
use crate::slope::SlopeParams;

const LIQUID_DIAMETER_MIN: f64 = 2.0;
const LIQUID_DIAMETER_MAX: f64 = 52.0;
const ICE_DIAMETER_MIN: f64 = 10.0;
const ICE_DIAMETER_MAX: f64 = 120.0;
const CONTENT_THRESHOLD: f64 = 1.0e-6;
const FRACTION_MAX: f64 = 1.0 - 1.0e-6;
const ICE_BLEND_FLOOR: f64 = 1.0e-12;

// Γ(3/(MUC+1)+1) / (2 Γ(2/(MUC+1)+1)); the cloud DSD uses MUC=2.
const LIQUID_RADIUS_FACTOR: f64 = 0.5538660837162362;
// Γ(3+MUI) / (2 Γ(4+MUI)); MUI=0.
const ICE_RADIUS_FACTOR: f64 = 1.0 / 6.0;

/// Bottom-first native layer arrays. Water moments are kg/kg dry air, density
/// is kg/m³ dry air, and temperature is dry potential temperature times Exner.
/// The number inputs are the raw NC and NI stored in the native checkpoint.
pub struct CloudInputs<'a, 'g> {
    pub qc: &'a [Var<'g>],
    pub qi: &'a [Var<'g>],
    pub qs: &'a [Var<'g>],
    pub nc_raw: &'a [Var<'g>],
    pub ni_raw: &'a [Var<'g>],
    pub rho_d: &'a [Var<'g>],
    pub temperature_k: &'a [Var<'g>],
}

/// Top-first RTTOV fields: contents in g/m³, effective diameters in µm.
pub struct CloudProfiles<'g> {
    pub clw: Vec<Var<'g>>,
    pub ciw: Vec<Var<'g>>,
    pub deff_liq: Vec<Var<'g>>,
    pub deff_ice: Vec<Var<'g>>,
    pub cfrac: Vec<Var<'g>>,
}

fn snow_inverse_slope<'g>(
    qs: Var<'g>,
    rho_d: Var<'g>,
    temperature: Var<'g>,
    params: &SlopeParams,
) -> Var<'g> {
    if qs.value() <= qs.constant(1.0e-9).value() {
        return qs.constant((1.0_f32 / 180000.0_f32) as f64);
    }
    // Only the snow size uses temperature here. The moist-density air-property
    // factors in the full coordinator preamble affect fall speed, not size.
    let n0_factor = ((273.15 - temperature) * 0.12).exp().clamp(1.0, 50000.0);
    let ratio = params.pidn0s * n0_factor / (qs * rho_d).maxf(1.0e-30);
    1.0 / (ratio.maxf(1.0e-30).ln() * 0.25).exp()
}

/// Build the cloud portion of one native RTTOV column, with an optional clear
/// reference-atmosphere prefix. Supply the column's selected land/sea `ncmin`
/// here. The other land/sea-dependent preamble outputs do not feed these fields.
pub fn cloud_profiles<'g>(
    tape: &'g Tape,
    state: CloudInputs<'_, 'g>,
    _land: bool,
    ncmin: f64,
    upper_count: usize,
) -> Result<CloudProfiles<'g>, String> {
    let levels = state.qc.len();
    if levels == 0 {
        return Err("native optical column is empty".into());
    }
    if !ncmin.is_finite() || ncmin < 0.0 || !tape.constant(ncmin).value().is_finite() {
        return Err("native optical ncmin must be finite and nonnegative".into());
    }
    for (name, field, minimum) in [
        ("QC", state.qc, 0.0),
        ("QI", state.qi, 0.0),
        ("QS", state.qs, 0.0),
        ("NC", state.nc_raw, 0.0),
        ("NI", state.ni_raw, 0.0),
        ("dry density", state.rho_d, 0.0),
        ("temperature", state.temperature_k, f64::NEG_INFINITY),
    ] {
        if field.len() != levels {
            return Err(format!(
                "native optical {name} must match the {levels}-level column"
            ));
        }
        for (k, &value) in field.iter().enumerate() {
            if !tape.owns(value) || !value.value().is_finite() || value.value() < minimum {
                return Err(format!("invalid native optical {name} at level {k}"));
            }
        }
    }

    let zero = tape.constant(0.0);
    let liq_floor = tape.constant(LIQUID_DIAMETER_MIN);
    let ice_floor = tape.constant(ICE_DIAMETER_MIN);
    let mut output = CloudProfiles {
        clw: vec![zero; upper_count],
        ciw: vec![zero; upper_count],
        deff_liq: vec![liq_floor; upper_count],
        deff_ice: vec![ice_floor; upper_count],
        cfrac: vec![zero; upper_count],
    };
    let cloud_params = CloudDsdParams::default();
    let species_params = SlopeParams::default();
    for k in (0..levels).rev() {
        let qc = state.qc[k];
        let qi = state.qi[k];
        let qs = state.qs[k];
        let rho_d = state.rho_d[k];
        let temperature = state.temperature_k[k];
        if rho_d.value() <= 0.0 {
            return Err(format!(
                "native optical dry density must be positive at level {k}"
            ));
        }

        // _optical_cloud_state supplies N_raw/rho_d; the bridge then converts
        // this coordinate to volume concentration using that same live rho_d.
        let nc_dry = state.nc_raw[k] / rho_d;
        let ni_dry = state.ni_raw[k] / rho_d;
        if !nc_dry.value().is_finite() || !ni_dry.value().is_finite() {
            return Err(format!("invalid native dry-air number moment at level {k}"));
        }
        if qc.value() > 0.0 && nc_dry.value() <= 0.0 {
            return Err(format!(
                "active QC requires positive native NC at level {k}"
            ));
        }
        if qi.value() > 0.0 && ni_dry.value() <= 0.0 {
            return Err(format!(
                "active QI requires positive native NI at level {k}"
            ));
        }
        let nc = nc_dry * rho_d;
        let ni = ni_dry * rho_d;
        let slope_liquid = cloud_slope(qc, nc, rho_d, ncmin.max(0.01), &cloud_params);
        let slope_ice = if qi.value() <= qi.constant(1.0e-15).value() {
            tape.constant((1.0_f32 / 1820000.0_f32) as f64)
        } else {
            species_slope(qi, ni, rho_d, species_params.pidni, 3.0, 1820000.0, 9080.0)
        };
        let slope_snow = snow_inverse_slope(qs, rho_d, temperature, &species_params);
        let radius_liquid = (slope_liquid * LIQUID_RADIUS_FACTOR).clamp(2.51e-6, 50.0e-6) * 1.0e6;
        let radius_ice = (slope_ice * ICE_RADIUS_FACTOR).clamp(10.01e-6, 125.0e-6) * 1.0e6;
        let radius_snow = (0.5 * slope_snow).clamp(25.0e-6, 999.0e-6) * 1.0e6;
        let liquid = (rho_d * qc * 1.0e3).maxf(0.0);
        let ice_only = (rho_d * qi * 1.0e3).maxf(0.0);
        let snow = (rho_d * qs * 1.0e3).maxf(0.0);
        let ice = ice_only + snow;
        let blended_radius =
            (ice_only * radius_ice + snow * radius_snow) / ice.maxf(ICE_BLEND_FLOOR);
        let deff_liquid = (2.0 * radius_liquid).clamp(LIQUID_DIAMETER_MIN, LIQUID_DIAMETER_MAX);
        let deff_ice = (2.0 * blended_radius).clamp(ICE_DIAMETER_MIN, ICE_DIAMETER_MAX);
        let total = liquid + ice;
        if [liquid, ice, deff_liquid, deff_ice, total]
            .iter()
            .any(|v| !v.value().is_finite())
        {
            return Err(format!("non-finite RTTOV cloud field at native level {k}"));
        }
        let fraction = if total.value() > tape.constant(CONTENT_THRESHOLD).value() {
            tape.constant(FRACTION_MAX)
        } else {
            zero
        };
        output.clw.push(liquid);
        output.ciw.push(ice);
        output.deff_liq.push(deff_liquid);
        output.deff_ice.push(deff_ice);
        output.cfrac.push(fraction);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Precision;

    const INPUT: [[f64; 4]; 7] = [
        [1.0e-4, 2.0e-4, 0.0, 0.0],
        [1.0e-4, 5.0e-4, 0.0, 0.0],
        [1.0e-5, 1.0e-4, 1.0e-4, 0.0],
        [4.0e7, 1.0e8, 0.0, 0.0],
        [1.0e5, 3.0e5, 0.0, 0.0],
        [1.2, 0.85, 0.5, 0.3],
        [279.0, 264.0, 250.0, 228.0],
    ];

    fn inputs<'a, 'g>(v: &'a [[Var<'g>; 4]; 7]) -> CloudInputs<'a, 'g> {
        let [qc, qi, qs, nc_raw, ni_raw, rho_d, temperature_k] = v;
        CloudInputs {
            qc,
            qi,
            qs,
            nc_raw,
            ni_raw,
            rho_d,
            temperature_k,
        }
    }

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance * expected.abs().max(1.0e-20),
            "{actual} != {expected}"
        );
    }

    #[test]
    fn matches_native_cloud_oracle_and_its_number_density_temperature_derivatives() {
        // Direct values and VJP rows from the fp64 Python cloud bridge, using
        // clear, snow-only, and mixed layers with a clear reference prefix.
        let tape = Tape::new(Precision::F64);
        let v = INPUT.map(|field| field.map(|value| tape.input(value)));
        let out = cloud_profiles(&tape, inputs(&v), true, 10.0, 1).unwrap();
        for (field, expected) in [
            (&out.clw, [0.0, 0.0, 0.0, 0.17, 0.12]),
            (&out.ciw, [0.0, 0.0, 0.05, 0.51, 0.132]),
            (
                &out.deff_liq,
                [2.0, 5.02, 5.02, 16.40280210594343, 19.821757509976646],
            ),
            (
                &out.deff_ice,
                [10.0, 10.0, 120.0, 103.65254144208626, 61.49710249541642],
            ),
            (&out.cfrac, [0.0, 0.0, 0.999999, 0.999999, 0.999999]),
        ] {
            for (&value, expected) in field.iter().zip(expected) {
                close(value.value(), expected, 2.0e-14);
            }
        }
        let wrt = v.map(|field| field[1]);
        let grad = tape.vjp(&[(out.deff_ice[3], 1.0)], &wrt).unwrap();
        for (actual, expected) in grad.into_iter().zip([
            0.0,
            -101186.81335558227,
            787430.2423767243,
            0.0,
            -2.9819759992035287e-5,
            33.117197129272114,
            2.304442747472484,
        ]) {
            close(actual, expected, 2.0e-14);
        }
        let grad = tape
            .jvp(
                &[(v[0][1], 1.0), (v[3][1], 1.0e8), (v[5][1], 1.0)],
                &[out.deff_liq[3], out.cfrac[3]],
            )
            .unwrap();
        close(
            grad[0],
            27338.004324641708 - 5.4676008649283426 + 6.43247160579805,
            2.0e-14,
        );
        assert_eq!(grad[1], 0.0);
    }

    #[test]
    fn cloud_number_gate_works_in_both_precisions_and_rejects_inconsistent_moments() {
        for precision in [Precision::F32, Precision::F64] {
            let tape = Tape::new(precision);
            let mut v = INPUT.map(|field| field.map(|value| tape.input(value)));
            let out = cloud_profiles(&tape, inputs(&v), true, 2.0e8, 0).unwrap();
            close(out.deff_liq[3].value(), 5.02, 2.0e-7);
            assert_eq!(
                tape.jvp(&[(v[3][0], 1.0)], &[out.deff_liq[3]]).unwrap(),
                [0.0]
            );
            v[3][0] = tape.input(0.0);
            assert_eq!(
                cloud_profiles(&tape, inputs(&v), true, 10.0, 0)
                    .err()
                    .as_deref(),
                Some("active QC requires positive native NC at level 0"),
            );
            v[0][0] = tape.input(0.0);
            assert!(cloud_profiles(&tape, inputs(&v), true, 10.0, 0).is_ok());
        }
    }
}
