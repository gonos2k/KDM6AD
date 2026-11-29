//! Native mass levels and P8W interfaces in RTTOV pressure order.

use crate::autodiff::{Precision, Tape, Var};

/// WRF-native bottom-to-top state. Pressure is Pa and interface geopotential
/// is m² s⁻². Vapor is a mass mixing ratio per unit dry air.
pub struct NativeColumn<'a, 'g> {
    pub thm_pert: &'a [Var<'g>],
    pub qv: &'a [Var<'g>],
    pub p_center_pa: &'a [Var<'g>],
    pub phi_interfaces: &'a [Var<'g>],
}

#[derive(Clone, Copy, Debug)]
pub struct ProfileConfig {
    pub alpha: f64,
    pub t0: f64,
    pub kappa: f64,
    pub p0: f64,
    pub g: f64,
}

/// Fixed top-to-bottom reference state for the upper extension.
pub struct Upper<'a> {
    pub p_lay_hpa: &'a [f64],
    pub p_half_hpa: &'a [f64],
    pub t_k: &'a [f64],
    pub q_ppmv: &'a [f64],
    pub count: usize,
}

/// Top-to-bottom RTTOV input, with pressure in hPa and moist-air vapor in ppmv.
#[derive(Debug)]
pub struct Profiles<'g> {
    pub t_lay: Vec<Var<'g>>,
    pub q_lay: Vec<Var<'g>>,
    pub p_lay: Vec<Var<'g>>,
    pub p_half: Vec<Var<'g>>,
}

const M_DRY_AIR: f64 = 28.9647e-3;
const M_WATER_VAPOR: f64 = 18.01528e-3;

pub fn native_profiles<'g>(
    tape: &'g Tape,
    state: NativeColumn<'_, 'g>,
    fnm: &[f64],
    fnp: &[f64],
    config: ProfileConfig,
    upper: Option<Upper<'_>>,
) -> Result<Profiles<'g>, String> {
    if tape.precision() != Precision::F64 {
        return Err("native RTTOV profiles require an f64 tape".into());
    }
    let ProfileConfig {
        alpha,
        t0,
        kappa,
        p0,
        g,
    } = config;
    if [alpha, t0, kappa, p0, g]
        .iter()
        .any(|x| !x.is_finite() || *x <= 0.0)
    {
        return Err("native profile constants must be positive and finite".into());
    }
    let n = state.thm_pert.len();
    let p = state.p_center_pa;
    let phi = state.phi_interfaces;
    if n < 2 || [state.qv.len(), p.len(), fnm.len(), fnp.len()] != [n; 4] || phi.len() != n + 1 {
        return Err(
            "native profiles require L >= 2 centers, L+1 interfaces, and L eta weights".into(),
        );
    }
    if [state.thm_pert, state.qv, p, phi]
        .into_iter()
        .flatten()
        .any(|v| !tape.owns(*v) || !v.value().is_finite())
        || fnm.iter().chain(fnp).any(|v| !v.is_finite())
    {
        return Err(
            "native inputs must be finite and Vars must belong to the supplied tape".into(),
        );
    }
    // Value-only validation selects the domain. The formulas below retain AD.
    if state.thm_pert.iter().any(|v| v.value() + t0 <= 0.0)
        || state.qv.iter().any(|v| v.value() < 0.0)
        || p.iter().any(|v| v.value() <= 0.0)
        || p.windows(2).any(|v| v[0].value() <= v[1].value())
        || phi.windows(2).any(|v| v[0].value() >= v[1].value())
    {
        return Err(
            "native temperature, vapor, pressure or geopotential is outside its domain".into(),
        );
    }

    let z: Vec<_> = phi.iter().map(|&v| v / g).collect();
    let mid = |k: usize| 0.5 * (z[k] + z[k + 1]);
    let w_bottom = (z[0] - mid(1)) / (mid(0) - mid(1));
    let bottom = w_bottom * p[0] + (1.0 - w_bottom) * p[1];
    let w_top = (z[n] - mid(n - 2)) / (mid(n - 1) - mid(n - 2));
    let top = (w_top * p[n - 1].ln() + (1.0 - w_top) * p[n - 2].ln()).exp();
    let mut p8w = Vec::with_capacity(n + 1);
    p8w.push(bottom);
    p8w.extend((1..n).map(|k| fnm[k] * p[k] + fnp[k] * p[k - 1]));
    p8w.push(top);
    if p8w
        .iter()
        .any(|v| !v.value().is_finite() || v.value() <= 0.)
        || (0..n).any(|k| !(p8w[k + 1].value() < p[k].value() && p[k].value() < p8w[k].value()))
    {
        return Err("native mass-level pressure must interleave positive P8W interfaces".into());
    }

    let mut profiles = match upper {
        Some(refs) => upper_profiles(tape, refs, top / 100.0)?,
        None => Profiles {
            t_lay: Vec::new(),
            q_lay: Vec::new(),
            p_lay: Vec::new(),
            p_half: Vec::new(),
        },
    };
    for k in (0..n).rev() {
        let theta = (state.thm_pert[k] + t0) / (1.0 + alpha * state.qv[k]);
        profiles.t_lay.push(theta * (p[k] / p0).powf(kappa));
        let moles = state.qv[k].clamp(0.0, f64::INFINITY) / M_WATER_VAPOR;
        profiles
            .q_lay
            .push(1.0e6 * moles / (1.0 / M_DRY_AIR + moles));
        profiles.p_lay.push(p[k] / 100.0);
    }
    profiles
        .p_half
        .extend(p8w.into_iter().rev().map(|v| v / 100.0));
    let ngrids = profiles.p_lay.len();
    if [
        &profiles.t_lay,
        &profiles.q_lay,
        &profiles.p_lay,
        &profiles.p_half,
    ]
    .into_iter()
    .flatten()
    .any(|v| !v.value().is_finite())
        || (0..ngrids).any(|k| {
            !(profiles.p_half[k].value() < profiles.p_lay[k].value()
                && profiles.p_lay[k].value() < profiles.p_half[k + 1].value())
        })
    {
        return Err("RTTOV profiles must be finite with interleaved increasing pressure".into());
    }
    Ok(profiles)
}

fn upper_profiles<'g>(
    tape: &'g Tape,
    upper: Upper<'_>,
    native_top: Var<'g>,
) -> Result<Profiles<'g>, String> {
    let Upper {
        p_lay_hpa: p,
        p_half_hpa: half,
        t_k: t,
        q_ppmv: q,
        count,
    } = upper;
    let n = p.len();
    if n < 2 || half.len() != n + 1 || t.len() != n || q.len() != n || !(2..=n).contains(&count) {
        return Err("invalid fixed upper reference shapes or layer count".into());
    }
    if [p, half, t, q]
        .into_iter()
        .flatten()
        .any(|v| !v.is_finite())
        || half[0] < 0.0
        || t.iter().any(|&v| v <= 0.0)
        || q.iter().any(|&v| v < 0.0)
        || (0..n).any(|k| !(half[k] < p[k] && p[k] < half[k + 1]))
    {
        return Err("invalid fixed upper reference pressure, temperature or humidity".into());
    }
    let lower = half[count - 1];
    if !(lower < native_top.value() && native_top.value() < half[count]) {
        return Err("native top pressure is outside the fixed upper-count bracket".into());
    }
    let partial = (lower * native_top).sqrt();
    let hi = p.partition_point(|&v| v < partial.value());
    if hi == 0 || hi == n || partial.value() == p[hi] {
        return Err("partial top layer has no interior reference interpolation bracket".into());
    }
    let lo = hi - 1;
    let weight = (partial.ln() - p[lo].ln()) / (p[hi].ln() - p[lo].ln());
    let prefix = |values: &[f64], last| {
        values[..count - 1]
            .iter()
            .map(|&v| tape.constant(v))
            .chain([last])
            .collect()
    };
    Ok(Profiles {
        t_lay: prefix(t, t[lo] + weight * (t[hi] - t[lo])),
        q_lay: prefix(q, q[lo] + weight * (q[hi] - q[lo])),
        p_lay: prefix(p, partial),
        p_half: half[..count].iter().map(|&v| tape.constant(v)).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: ProfileConfig = ProfileConfig {
        alpha: 1.61,
        t0: 300.,
        kappa: 2.0 / 7.0,
        p0: 100_000.,
        g: 10.,
    };

    fn sample<'g>(tape: &'g Tape, perturb: f64) -> (Profiles<'g>, Var<'g>) {
        let top = tape.input(70_000. + perturb);
        let upper = Upper {
            p_lay_hpa: &[50., 250., 510., 680.],
            p_half_hpa: &[0., 100., 400., 620., 750.],
            t_k: &[210., 220., 240., 270.],
            q_ppmv: &[2., 3., 2000., 5000.],
            count: 3,
        };
        let profiles = native_profiles(
            tape,
            NativeColumn {
                thm_pert: &[tape.input(1.), tape.input(2.)],
                qv: &[tape.input(0.01), tape.input(0.004)],
                p_center_pa: &[tape.input(90_000.), top],
                phi_interfaces: &[tape.input(0.), tape.input(1000.), tape.input(3000.)],
            },
            &[0., 0.3],
            &[0., 0.7],
            CONFIG,
            Some(upper),
        )
        .unwrap();
        (profiles, top)
    }

    #[test]
    fn preserves_native_centers_and_interfaces() {
        let tape = Tape::new(Precision::F64);
        let (result, _) = sample(&tape, 0.);
        assert_eq!(result.p_lay.len(), 5);
        assert_eq!(result.p_half.len(), 6);
        assert_eq!(result.p_lay[3].value(), 700.);
        assert_eq!(result.p_lay[4].value(), 900.);
        assert_eq!(result.p_half[4].value(), 840.);
        assert!((result.p_half[5].value() - 966.6666666666666).abs() < 1e-12);
        assert!(
            (result.t_lay[4].value() - 301. / 1.0161 * 0.9_f64.powf(CONFIG.kappa)).abs() < 1e-12
        );
        let w = 0.01 / M_WATER_VAPOR;
        assert!((result.q_lay[4].value() - 1e6 * w / (1. / M_DRY_AIR + w)).abs() < 1e-10);
        // Python native_to_rttov_profile, using this same native/upper fixture.
        assert!((result.p_half[3].value() - 592.0182030793511).abs() < 1e-12);
        assert!((result.p_lay[2].value() - 486.62848378587586).abs() < 1e-12);
        assert!((result.t_lay[2].value() - 238.68406554796965).abs() < 1e-12);
        assert!((result.q_lay[2].value() - 1868.6039449647708).abs() < 1e-10);
    }

    #[test]
    fn live_upper_temperature_and_humidity_pressure_pullback() {
        let tape = Tape::new(Precision::F64);
        let (result, top) = sample(&tape, 0.);
        fn loss<'g>(p: &Profiles<'g>) -> Var<'g> {
            p.t_lay[2] + 0.2 * p.q_lay[2] + 0.15 * p.p_half[3]
        }
        let output = loss(&result);
        let push = tape.jvp(&[(top, 1.)], &[output]).unwrap()[0];
        let pull = tape.vjp(&[(output, 1.)], &[top]).unwrap()[0];
        let plus = Tape::new(Precision::F64);
        let minus = Tape::new(Precision::F64);
        let fd =
            (loss(&sample(&plus, 0.01).0).value() - loss(&sample(&minus, -0.01).0).value()) / 0.02;
        assert!(push.abs() > 1e-5);
        assert!((pull - push).abs() < 1e-13);
        assert!((pull - 0.009117448401781702).abs() < 1e-14);
        assert!((fd - push).abs() < 1e-8, "fd={fd} push={push}");
    }

    #[test]
    fn rejects_noninterleaving_pressure() {
        let t = Tape::new(Precision::F64);
        let v = |x| t.constant(x);
        let result = native_profiles(
            &t,
            NativeColumn {
                thm_pert: &[v(1.), v(2.)],
                qv: &[v(0.01), v(0.004)],
                p_center_pa: &[v(90_000.), v(70_000.)],
                phi_interfaces: &[v(0.), v(1000.), v(3000.)],
            },
            &[0., 0.],
            &[0., 1.],
            CONFIG,
            None,
        );
        assert!(result.unwrap_err().contains("interleave"));
    }
}
