//! Sequential cloud, ice, rain, snow and graupel source budgets.
//!
//! Mirrors `scale_rates_for_conservation_torch` for one scalar native cell.
//! Cold and warm gates follow `supcol >= 0` and `< 0`, respectively. Each
//! budget uses already-limited rates from the preceding budget. This operation
//! is distinct from individual rate caps and from an applied-state ledger.

use crate::autodiff::{Precision, Var};
use crate::coord_types::{Layer, Rates};

fn factor<'g>(reservoir: Var<'g>, floor: f64, source: Var<'g>, dt: f64) -> Var<'g> {
    let value = reservoir.maxf(floor);
    let requested = source * dt;
    value / requested.max(value)
}

fn number_factor<'g>(reservoir: Var<'g>, ncmin: Option<f64>, source: Var<'g>, dt: f64) -> Var<'g> {
    let value = match ncmin {
        // The explicit per-cell floor is a tensor maximum in the oracle,
        // whose tie derivative differs from clamp's equality derivative.
        Some(floor) => reservoir.max(reservoir * 0.0 + floor),
        None => reservoir.maxf(1e-2),
    };
    value / (source * dt).max(value)
}

macro_rules! scale {
    ($r:ident, $f:expr, $($name:ident),+ $(,)?) => {{
        let factor = $f;
        $($r.$name = $r.$name * factor;)+
    }};
}

/// Apply the fourteen sequential source budgets for one coordinator cell.
///
/// `ncmin` chooses the host cell's cloud/ice number floor, or the reference
/// default 0.01 when absent. Inputs and `dt` must follow the coordinator's
/// finite, positive-step contract. Comparison branches use current values,
/// and derivatives follow those active branches through the same tape.
pub fn limit_rates<'g>(
    state: Layer<'g>,
    supcol: Var<'g>,
    mut r: Rates<'g>,
    dt: f64,
    ncmin: Option<f64>,
) -> Rates<'g> {
    const EPS: f64 = 1e-15;
    const QCRMIN: f64 = 1e-9;
    const NRMIN: f64 = 1e-2;
    // Tensor comparisons cast the scalar threshold to the tensor precision.
    let threshold = match state.qr.precision() {
        Precision::F32 => (1e-4_f32) as f64,
        Precision::F64 => 1e-4,
    };
    let d2 = if state.qr.value() < threshold && state.qs.value() < threshold {
        1.0
    } else {
        0.0
    };
    let d3 = if state.qr.value() < threshold {
        1.0
    } else {
        0.0
    };
    let (nd2, nd3) = (1.0 - d2, 1.0 - d3);

    if supcol.value() >= 0.0 {
        scale!(
            r,
            factor(
                state.qc,
                EPS,
                r.praut + r.pracw + r.paacw_adj + r.paacw_adj + r.piacw + r.pmulcs + r.pmulcg,
                dt
            ),
            praut,
            pracw,
            paacw_adj,
            piacw,
            pmulcs,
            pmulcg
        );
        scale!(
            r,
            factor(
                state.qi,
                EPS,
                r.psaut - r.pinud - r.pidep + r.praci + r.psaci + r.pgaci
                    - r.pmulcs
                    - r.pmulrs
                    - r.pmulcg
                    - r.pmulrg
                    - r.piacw,
                dt
            ),
            psaut,
            pinud,
            pidep,
            praci,
            psaci,
            pgaci,
            piacw,
            pmulcs,
            pmulrs,
            pmulcg,
            pmulrg
        );
        scale!(
            r,
            factor(
                state.qr,
                EPS,
                -r.praut - r.prevp - r.pracw
                    + r.piacr
                    + r.psacr_adj
                    + r.pgacr_adj
                    + r.pmulrs
                    + r.pmulrg,
                dt
            ),
            praut,
            prevp,
            pracw,
            piacr,
            psacr_adj,
            pgacr_adj,
            pmulrs,
            pmulrg
        );
        scale!(
            r,
            factor(
                state.qs,
                EPS,
                -(r.psdep + r.psaut + r.paacw_adj + r.piacr * d3 + r.praci * d3 - r.pracs * nd2
                    + r.psacr_adj * d2
                    + r.psaci),
                dt
            ),
            psdep,
            psaut,
            paacw_adj,
            piacr,
            praci,
            psaci,
            pracs,
            psacr_adj
        );
        scale!(
            r,
            factor(
                state.qg,
                EPS,
                -(r.pgdep
                    + r.piacr * nd3
                    + r.praci * nd3
                    + r.psacr_adj * nd2
                    + r.pracs * nd2
                    + r.pgaci
                    + r.paacw_adj
                    + r.pgacr_adj),
                dt
            ),
            pgdep,
            piacr,
            praci,
            psacr_adj,
            pracs,
            paacw_adj,
            pgaci,
            pgacr_adj
        );
        scale!(
            r,
            number_factor(
                state.nc,
                ncmin,
                r.nraut + r.nccol + r.nracw + r.niacw + r.naacw + r.naacw,
                dt
            ),
            nraut,
            nccol,
            nracw,
            naacw,
            niacw
        );
        scale!(
            r,
            number_factor(
                state.ni,
                ncmin,
                r.nraci + r.nsaci + r.ngaci + r.niacr + r.nsaut
                    - r.nmulcs
                    - r.nmulcg
                    - r.nmulrs
                    - r.nmulrg
                    - r.ninud,
                dt
            ),
            nraci,
            nsaci,
            ngaci,
            niacr,
            nsaut,
            ninud,
            nmulcs,
            nmulcg,
            nmulrs,
            nmulrg
        );
        scale!(
            r,
            factor(
                state.nr,
                NRMIN,
                -r.nraut + r.nraci + r.nrcol + r.niacr + r.nsacr + r.ngacr,
                dt
            ),
            nraci,
            nraut,
            nrcol,
            niacr,
            nsacr,
            ngacr
        );
    } else {
        scale!(
            r,
            factor(
                state.qc,
                EPS,
                r.praut + r.pracw + r.paacw_adj + r.paacw_adj,
                dt
            ),
            praut,
            pracw,
            paacw_adj
        );
        scale!(
            r,
            factor(
                state.qr,
                EPS,
                -r.paacw_adj - r.praut + r.pseml + r.pgeml - r.pracw - r.paacw_adj - r.prevp,
                dt
            ),
            praut,
            prevp,
            pracw,
            paacw_adj,
            pseml,
            pgeml
        );
        scale!(
            r,
            factor(state.qs, QCRMIN, -r.pseml - r.psevp, dt),
            psevp,
            pseml
        );
        scale!(
            r,
            factor(state.qg, QCRMIN, -(r.pgevp + r.pgeml), dt),
            pgevp,
            pgeml
        );
        scale!(
            r,
            number_factor(
                state.nc,
                ncmin,
                r.nraut + r.nccol + r.nracw + r.naacw + r.naacw,
                dt
            ),
            nraut,
            nccol,
            nracw,
            naacw
        );
        scale!(
            r,
            factor(state.nr, NRMIN, -r.nraut + r.nrcol - r.nseml - r.ngeml, dt),
            nraut,
            nrcol,
            nseml,
            ngeml
        );
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autodiff::Tape;

    fn state<'g>(tape: &'g Tape) -> Layer<'g> {
        let v = tape.constant(10.0);
        Layer {
            t: v,
            qv: v,
            qc: v,
            qr: v,
            qi: v,
            qs: v,
            qg: v,
            nccn: v,
            nc: v,
            ni: v,
            nr: v,
            bg: v,
        }
    }

    #[test]
    fn cold_budgets_scale_shared_rates_sequentially() {
        let t = Tape::new(Precision::F64);
        let mut s = state(&t);
        s.qc = t.constant(2.0);
        s.qi = t.constant(0.25);
        let mut r = Rates::zero(&t);
        r.piacw = t.constant(2.0);
        r.praut = t.constant(2.0);
        r.psaut = t.constant(1.5);
        let out = limit_rates(s, t.constant(1.0), r, 1.0, None);
        // Cloud budget halves piacw/praut. The ice budget then reads piacw=1,
        // so ice source is 1.5 - 1 = .5 and scales both by another half.
        assert!((out.praut.value() - 1.0).abs() < 1e-14);
        assert!((out.piacw.value() - 0.5).abs() < 1e-14);
        assert!((out.psaut.value() - 0.75).abs() < 1e-14);
    }

    #[test]
    fn explicit_number_floor_uses_tensor_maximum_tie_derivative() {
        let tape = Tape::new(Precision::F64);
        let mut layer = state(&tape);
        let nc = tape.input(2.0);
        layer.nc = nc;
        let mut rates = Rates::zero(&tape);
        rates.nraut = tape.constant(4.0);
        let result = limit_rates(layer, tape.constant(-1.0), rates, 1.0, Some(2.0));
        let grad = tape.jvp(&[(nc, 1.0)], &[result.nraut]).unwrap()[0];
        assert!((grad - 0.5).abs() < 1e-14);
    }

    #[test]
    fn warm_and_cold_number_floors_and_boundary_gate() {
        let t = Tape::new(Precision::F64);
        let mut s = state(&t);
        s.nc = t.constant(1.0);
        let mut r = Rates::zero(&t);
        r.nraut = t.constant(4.0);
        let warm = limit_rates(s, t.constant(-1.0), r, 1.0, Some(2.0));
        let cold_boundary = limit_rates(s, t.constant(0.0), r, 1.0, Some(2.0));
        assert!((warm.nraut.value() - 2.0).abs() < 1e-14);
        assert!((cold_boundary.nraut.value() - 2.0).abs() < 1e-14);
    }
}
