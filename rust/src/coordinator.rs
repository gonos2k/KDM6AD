//! KDM6 per-layer process ordering and shared state update.

use crate::activation::{apply_satadj_step, ActivationInput};
use crate::autodiff::{Tape, Var};
use crate::cleanup::{
    apply_dsd_number_limiters, apply_threshold_cleanup, reclassify_large_ice_to_snow,
    reclassify_small_rain_to_cloud, CleanupParams,
};
use crate::cold::*;
use crate::coord_types::{Layer, Rates};
use crate::inline_physics::{
    apply_homogeneous_freeze_supercold, apply_melt_freeze_inline, InlineMeltFreeze,
};
use crate::melt_freeze::*;
use crate::preamble::{diagnose_layer, diagnose_layer_with_retained, Pre};
use crate::rate_budget::limit_rates;
use crate::satadj::SatAdjParams;
use crate::slope::SpeciesSlope;
use crate::thermo::{compute_diffac, ThermoParams};
use crate::warm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessReference {
    PythonOracle,
    Lc05Paired,
}

/// Run a single process interval after sedimentation, in reference order.
pub fn advance_layer<'g>(
    tape: &'g Tape,
    state: Layer<'g>,
    rho: Var<'g>,
    pressure: Var<'g>,
    land: bool,
    ncmin: Option<f64>,
    dt: f64,
) -> Layer<'g> {
    advance_layer_with_reference(
        tape,
        state,
        rho,
        pressure,
        land,
        ncmin,
        dt,
        ProcessReference::Lc05Paired,
    )
}

pub(crate) fn advance_layer_with_reference<'g>(
    tape: &'g Tape,
    state: Layer<'g>,
    rho: Var<'g>,
    pressure: Var<'g>,
    land: bool,
    ncmin: Option<f64>,
    dt: f64,
    reference: ProcessReference,
) -> Layer<'g> {
    let therm = ThermoParams::default();
    let nc_floor = ncmin.unwrap_or(0.01);
    let entry = diagnose_layer(tape, state, rho, pressure, land, nc_floor);
    let state = reclamp_volume(state, entry.progb.bg, reference, true);
    let d1 = melting(
        MeltingInputs {
            qs: state.qs,
            qg: state.qg,
            qi: state.qi,
            ni: state.ni,
            t: state.t,
            den: rho,
            rhox: entry.progb.rhox,
            cpm: entry.cpm,
            n0so: entry.n0so,
            n0go: entry.n0go,
            n0sfac: entry.slope.n0sfac,
            work2: entry.work2,
            precg2: entry.progb.precg2,
            rslope_s: entry.slope.snow.inverse_slope,
            rslope2_s: entry.slope.snow.slope2,
            rslopeb_s: entry.slope.snow.slope_b,
            rslopemu_s: entry.slope.snow.slope_mu,
            rslope_g: entry.slope.graupel.inverse_slope,
            rslope2_g: entry.slope.graupel.slope2,
            rslopeb_g: entry.slope.graupel.slope_b,
            rslopemu_g: entry.slope.graupel.slope_mu,
        },
        MeltingParams::default(),
        dt,
    );
    let z = tape.constant(0.);
    let zero = InlineMeltFreeze {
        psmlt: z,
        pgmlt: z,
        pimlt_qi: z,
        pimlt_ni: z,
        sfac_melt: z,
        gfac_melt: z,
        delta_brs_melt: z,
        pinuc: z,
        ninuc: z,
        pfrzdtc: z,
        nfrzdtc: z,
        pfrzdtr: z,
        nfrzdtr: z,
        delta_brs_freeze: z,
    };
    let after_melt = apply_melt_freeze_inline(
        state,
        InlineMeltFreeze {
            psmlt: d1.psmlt,
            pgmlt: d1.pgmlt,
            pimlt_qi: d1.pimlt_qi,
            pimlt_ni: d1.pimlt_ni,
            sfac_melt: d1.sfac,
            gfac_melt: d1.gfac,
            delta_brs_melt: d1.delta_brs,
            ..zero
        },
        entry.supcol,
        entry.cpm,
        entry.xl,
        dt,
        therm.xls,
    );
    let homogeneous = apply_homogeneous_freeze_supercold(after_melt, &therm, 40.);
    let mut pre1 = rebuild(
        tape,
        homogeneous,
        rho,
        pressure,
        land,
        nc_floor,
        entry,
        entry,
    );
    let mut working = reclamp_volume(homogeneous, pre1.progb.bg, reference, true);
    snap_working_numbers(&mut working, &mut pre1, rho, nc_floor);
    let cl = pre1.rslopec;
    // The freezing loop takes supcol before homogeneous freezing heats the cell.
    let freeze_supcol = match reference {
        ProcessReference::PythonOracle => pre1.supcol,
        ProcessReference::Lc05Paired => crate::thermo::compute_supcol(after_melt.t, &therm),
    };
    let contact = contact_freezing(
        ContactInputs {
            qc: working.qc,
            nc: working.nc,
            t: working.t,
            p: pressure,
            den: rho,
            n0c: pre1.n0c,
            rslopec2: cl * cl,
            rslopec3: cl * cl * cl,
            rslopecmu: pre1.rslopecmu,
            supcol: freeze_supcol,
            ncmin: ncmin.map(|v| tape.constant(v)),
        },
        ContactParams::default(),
        dt,
    );
    let bigg_cloud = bigg_cloud_freezing(
        BiggCloudInputs {
            qc: working.qc - contact.pinuc,
            nc: working.nc - contact.ninuc,
            den: rho,
            n0c: pre1.n0c,
            rslopec: cl,
            rslopecd: pre1.rslopecd,
            rslopecmu: pre1.rslopecmu,
            supcol: freeze_supcol,
            ncmin: ncmin.map(|v| tape.constant(v)),
        },
        BiggCloudParams::default(),
        dt,
    );
    let rain = pre1.slope.rain;
    let bigg_rain = bigg_rain_freezing(
        BiggRainInputs {
            qr: working.qr,
            nr: working.nr,
            den: rho,
            n0r: pre1.n0r,
            rslope_r: rain.inverse_slope,
            rsloped_r: rain.slope_d,
            rslopemu_r: rain.slope_mu,
            supcol: freeze_supcol,
        },
        BiggRainParams::default(),
        dt,
    );
    working = apply_melt_freeze_inline(
        working,
        InlineMeltFreeze {
            pinuc: contact.pinuc,
            ninuc: contact.ninuc,
            pfrzdtc: bigg_cloud.pfrzdtc,
            nfrzdtc: bigg_cloud.nfrzdtc,
            pfrzdtr: bigg_rain.pfrzdtr,
            nfrzdtr: bigg_rain.nfrzdtr,
            delta_brs_freeze: bigg_rain.delta_brs,
            ..zero
        },
        entry.supcol,
        entry.cpm,
        entry.xl,
        dt,
        therm.xls,
    );
    let mut pre2 = rebuild(tape, working, rho, pressure, land, nc_floor, entry, pre1);
    working = reclamp_volume(working, pre2.progb.bg, reference, true);
    snap_working_numbers(&mut working, &mut pre2, rho, nc_floor);
    let rates = diagnose_rates(tape, working, rho, pre2, ncmin, dt);
    let rates = limit_rates(working, pre2.supcol, rates, dt, ncmin);
    let mut updated = match reference {
        ProcessReference::PythonOracle => apply_oracle_rates(working, pre2, rates, therm.xls, dt),
        ProcessReference::Lc05Paired => apply_rates(working, pre2, rates, therm.xls, dt),
    };
    let final_bg =
        crate::progb::progb_param(updated.qg, updated.bg, crate::progb::ProgBParams::default()).bg;
    updated = reclamp_volume(updated, final_bg, reference, false);
    let cleanup = CleanupParams::default();
    updated = reclassify_ice(updated, rho, &cleanup, reference);
    updated = reclassify_small_rain_to_cloud(updated, rho, &cleanup);
    let adjusted = apply_satadj_step(
        tape,
        ActivationInput {
            t: updated.t,
            qv: updated.qv,
            qc: updated.qc,
            nc: updated.nc,
            nccn: updated.nccn,
            pressure,
            density: rho,
            xl: entry.xl,
            cpm: entry.cpm,
        },
        &therm,
        &SatAdjParams::default(),
        dt,
    );
    updated.t = adjusted.t;
    updated.qv = adjusted.qv;
    updated.qc = adjusted.qc;
    updated.nc = adjusted.nc;
    updated.nccn = adjusted.nccn;
    updated = apply_threshold_cleanup(updated, &cleanup);
    limit_numbers(updated, rho, ncmin, &cleanup, reference)
}

fn reclassify_ice<'g>(
    state: Layer<'g>,
    rho: Var<'g>,
    cleanup: &CleanupParams,
    reference: ProcessReference,
) -> Layer<'g> {
    // LC05's Picons gate does not require positive ice number. For zero
    // number, the log floor and inverse-slope cap select the largest size.
    // Python's reclassification retains its positive-number requirement.
    if reference == ProcessReference::Lc05Paired && state.ni.value() <= 0. {
        const LAMDAI_MIN: f64 = 9080.;
        const DIAMETER_FACTOR: f64 = 1.8171205520629883;
        let diameter = state.qi.constant(1. / LAMDAI_MIN) * DIAMETER_FACTOR;
        if state.qi.value() > state.qi.constant(cleanup.qmin).value()
            && rho.value() > 0.
            && state.t.value() < state.t.constant(cleanup.t0c).value()
            && diameter.value() >= diameter.constant(cleanup.ice_diameter_threshold).value()
        {
            let zero = state.qi.constant(0.);
            return Layer {
                qs: state.qs + state.qi,
                qi: zero,
                ni: zero,
                ..state
            };
        }
    }
    reclassify_large_ice_to_snow(state, rho, cleanup)
}

fn limit_numbers<'g>(
    state: Layer<'g>,
    rho: Var<'g>,
    ncmin: Option<f64>,
    cleanup: &CleanupParams,
    reference: ProcessReference,
) -> Layer<'g> {
    let floor = ncmin.map(|n| state.ni.constant(n));
    let mut out = apply_dsd_number_limiters(state, rho, floor, cleanup);
    // The C++ final ice snap shares the per-cell cloud threshold. Python
    // keeps the fixed ice threshold. Restore the original variable (and
    // its derivative) for the paired branch below the local threshold.
    if reference == ProcessReference::Lc05Paired
        && floor.is_some_and(|n| state.ni.value() < n.value())
    {
        out.ni = state.ni;
    }
    out
}

fn reclamp_volume<'g>(
    mut s: Layer<'g>,
    diagnosed_volume: Var<'g>,
    reference: ProcessReference,
    legacy_volume_gate: bool,
) -> Layer<'g> {
    // Paired KDM stores ProgB's volume at each of the four calls. ProgB
    // already keeps the incoming variable and derivative in inactive cells.
    s.bg = if reference == ProcessReference::Lc05Paired
        || s.qg.value() > s.qg.constant(1.0e-9).value()
        || (legacy_volume_gate && s.bg.value() > s.bg.constant(1.0e-15).value())
    {
        diagnosed_volume
    } else {
        s.bg.constant(0.)
    };
    s
}

fn rebuild<'g>(
    tape: &'g Tape,
    s: Layer<'g>,
    rho: Var<'g>,
    pressure: Var<'g>,
    land: bool,
    ncmin: f64,
    entry: Pre<'g>,
    previous: Pre<'g>,
) -> Pre<'g> {
    let mut pre =
        diagnose_layer_with_retained(tape, s, rho, pressure, land, ncmin, Some(previous.progb));
    pre.cpm = entry.cpm;
    pre.xl = entry.xl;
    pre.qs1 = entry.qs1;
    pre.qs2 = entry.qs2;
    pre.rh_w = entry.rh_w;
    pre.rh_ice = entry.rh_ice;
    pre.supsat = entry.supsat;
    pre.supsat_ice = entry.supsat_ice;
    pre.qcr = entry.qcr;
    let thermo = ThermoParams::default();
    pre.work1_water = compute_diffac(pre.xl, pressure, s.t, rho, pre.qs1, &thermo);
    pre.work1_ice = compute_diffac(
        tape.constant(thermo.xls),
        pressure,
        s.t,
        rho,
        pre.qs2,
        &thermo,
    );
    pre.work1_r = pre.work1_water;
    pre
}

fn snap_working_numbers<'g>(s: &mut Layer<'g>, pre: &mut Pre<'g>, rho: Var<'g>, ncmin: f64) {
    fn snap<'g>(
        q: Var<'g>,
        n: Var<'g>,
        rho: Var<'g>,
        pid: f64,
        min: f64,
        max: f64,
    ) -> (Var<'g>, Var<'g>) {
        let qden = (q * rho).maxf(1.0e-30);
        let lambda = ((pid * n / qden).maxf(1.0e-30).ln() * ((1.0_f32 / 3.) as f64)).exp();
        let bounded = lambda.clamp(min, max);
        if lambda.value() != bounded.value() {
            (qden * bounded.powf(3.) / pid, bounded)
        } else {
            (n, bounded)
        }
    }
    if s.qc.value() >= s.qc.constant(1.0e-15).value()
        && s.nc.value() >= s.nc.constant(ncmin).value()
    {
        let (nc, lam) = snap(s.qc, s.nc, rho, 523.5988159179688, 1.2e4, 5e5);
        s.nc = nc;
        pre.n0c = 3. * nc * lam.powf(3.);
    }
    if s.qr.value() >= s.qr.constant(1.0e-9).value() && s.nr.value() >= s.nr.constant(0.01).value()
    {
        let (nr, lam) = snap(s.qr, s.nr, rho, 12566.37109375, 9.61e2, 3.5e4);
        s.nr = nr;
        pre.n0r = nr * (lam * lam);
    }
    if s.qi.value() >= s.qi.constant(1.0e-14).value() {
        let (ni, lam) = snap(s.qi, s.ni, rho, 1570.79638671875, 9.08e3, 1.82e6);
        s.ni = ni;
        pre.n0i = ni * lam;
    }
}

fn collection(s: SpeciesSlope<'_>) -> CollectionSlope<'_> {
    CollectionSlope {
        slope: s.inverse_slope,
        slope2: s.slope2,
        slope3: s.slope3,
        slopemu: s.slope_mu,
        sloped: s.slope_d,
    }
}

fn riming(s: SpeciesSlope<'_>) -> RimingSlope<'_> {
    RimingSlope {
        slope3: s.slope3,
        slopeb: s.slope_b,
        slopemu: s.slope_mu,
    }
}

fn evaporation_slope(s: SpeciesSlope<'_>) -> Slope<'_> {
    Slope {
        slope: s.inverse_slope,
        slope2: s.slope2,
        slopeb: s.slope_b,
        slopemu: s.slope_mu,
    }
}

fn diagnose_rates<'g>(
    tape: &'g Tape,
    s: Layer<'g>,
    rho: Var<'g>,
    pre: Pre<'g>,
    ncmin: Option<f64>,
    dt: f64,
) -> Rates<'g> {
    let mut r = Rates::zero(tape);
    let a = pre.slope;
    let sc = pre.rslopec * pre.rslopec * pre.rslopec;
    let aut = warm::autoconv(
        tape,
        s.qc,
        s.nc,
        s.qr,
        s.nr,
        rho,
        pre.qcr,
        pre.lenconcr,
        &warm::AutoconvParams::default(),
        ncmin,
        dt,
    );
    r.praut = aut.praut;
    r.nraut = aut.nraut;
    let acc = warm::accretion(
        tape,
        s.qc,
        s.nc,
        s.qr,
        s.nr,
        rho,
        pre.avedia_r,
        sc,
        a.rain.slope3,
        pre.lenconcr,
        &warm::AccretionParams::default(),
        dt,
    );
    r.pracw = acc.pracw;
    r.nracw = acc.nracw;
    let coll = warm::self_collection(
        tape,
        s.nc,
        s.nr,
        s.qr,
        pre.avedia_c,
        pre.avedia_r,
        sc,
        a.rain.slope3,
        pre.lenconcr,
        &warm::SelfCollectionParams::default(),
    );
    r.nrcol = coll.nrcol;
    r.nccol = coll.nccol;
    let evap = warm::rain_evap(
        tape,
        s.qr,
        pre.rh_w,
        pre.supsat,
        pre.n0r,
        pre.work1_r,
        pre.work2,
        a.rain.inverse_slope,
        a.rain.slope_b,
        a.rain.slope2,
        a.rain.slope_mu,
        &warm::RainEvapParams::default(),
        dt,
    );
    r.prevp = evap.prevp;
    r.rain_complete_evap = evap.rain_complete_evap;
    let (si, sr, ss, sg) = (
        collection(a.ice),
        collection(a.rain),
        collection(a.snow),
        collection(a.graupel),
    );
    let (vi, vr, vs, vg) = (
        a.cold_velocity_ice,
        a.cold_velocity_rain,
        a.cold_velocity_snow,
        a.cold_velocity_graupel,
    );
    (r.praci, r.piacr) = ice_accretion(
        tape,
        IceAccretionInputs {
            qi: s.qi,
            qr: s.qr,
            den: rho,
            n0i: pre.n0i,
            n0r: pre.n0r,
            vt_i: vi,
            vt_r: vr,
            ice: si,
            rain: sr,
        },
        IceAccretionParams::default(),
        dt,
    );
    (r.psaci, r.pgaci) = ice_to_snow_graupel(
        tape,
        IceToSnowGraupelInputs {
            qi: s.qi,
            qs: s.qs,
            qg: s.qg,
            den: rho,
            n0i: pre.n0i,
            n0s: pre.n0so,
            n0g: pre.n0go,
            n0sfac: a.n0sfac,
            supcol: pre.supcol,
            vt_i: vi,
            vt_s: vs,
            vt_g: vg,
            ice: si,
            snow: ss,
            graupel: sg,
        },
        IceToSnowGraupelParams::default(),
        dt,
    );
    (r.nraci, r.niacr, r.nsaci, r.ngaci) = number_accretion(
        tape,
        NumberAccretionInputs {
            qi: s.qi,
            qs: s.qs,
            qg: s.qg,
            qr: s.qr,
            ni: s.ni,
            nr: s.nr,
            n0i: pre.n0i,
            n0r: pre.n0r,
            n0sfac: a.n0sfac,
            supcol: pre.supcol,
            vt_i: vi,
            vt_r: vr,
            vt_s: vs,
            vt_g: vg,
            ice: si,
            rain: sr,
            snow: ss,
            graupel: sg,
        },
        NumberAccretionParams::default(),
        ncmin,
        dt,
    );
    let cwr = cloud_water_riming(
        tape,
        CloudWaterRimingInputs {
            qc: s.qc,
            nc: s.nc,
            qs: s.qs,
            qg: s.qg,
            qi: s.qi,
            denfac: pre.denfac,
            n0so: pre.n0so,
            n0go: pre.n0go,
            n0i: pre.n0i,
            n0c: pre.n0c,
            n0sfac: a.n0sfac,
            avtg: pre.progb.avtg,
            g3pbg: pre.progb.g3pbg,
            avedia_i: pre.avedia_i,
            supcol: pre.supcol,
            snow: riming(a.snow),
            graupel: riming(a.graupel),
            ice: riming(a.ice),
            rslopec: pre.rslopec,
            rslopecmu: pre.rslopecmu,
        },
        CloudWaterRimingParams::default(),
        ncmin,
        dt,
    );
    r.naacw = cwr.naacw;
    r.piacw = cwr.piacw;
    r.niacw = cwr.niacw;
    let collection = rain_snow_graupel_collection(
        tape,
        RainSnowGraupelCollectionInputs {
            qr: s.qr,
            qs: s.qs,
            qg: s.qg,
            nr: s.nr,
            den: rho,
            n0r: pre.n0r,
            n0so: pre.n0so,
            n0go: pre.n0go,
            n0sfac: a.n0sfac,
            supcol: pre.supcol,
            vt_r: vr,
            vt_s: vs,
            vt_g: vg,
            rain: sr,
            snow: ss,
            graupel: sg,
        },
        RainSnowGraupelCollectionParams::default(),
        dt,
    );
    r.pracs = collection.pracs;
    r.nsacr = collection.nsacr;
    r.ngacr = collection.ngacr;
    let hm = hallett_mossop(
        tape,
        HallettMossopInputs {
            paacw: cwr.paacw,
            psacr: collection.psacr,
            pgacr: collection.pgacr,
            qc: s.qc,
            qr: s.qr,
            qs: s.qs,
            qg: s.qg,
            t: s.t,
            den: rho,
        },
    );
    r.paacw_adj = hm.paacw_adj;
    r.psacr_adj = hm.psacr_adj;
    r.pgacr_adj = hm.pgacr_adj;
    r.pmulcs = hm.pmulcs;
    r.pmulcg = hm.pmulcg;
    r.pmulrs = hm.pmulrs;
    r.pmulrg = hm.pmulrg;
    r.nmulcs = hm.nmulcs;
    r.nmulcg = hm.nmulcg;
    r.nmulrs = hm.nmulrs;
    r.nmulrg = hm.nmulrg;
    let n = ice_nucleation(
        tape,
        pre.supcol,
        pre.supsat_ice,
        pre.rh_ice,
        r.prevp,
        s.ni,
        rho,
        dt,
    );
    r.pinud = n.pinud;
    r.ninud = n.ninud;
    let (ice, snow, graupel) = (
        evaporation_slope(a.ice),
        evaporation_slope(a.snow),
        evaporation_slope(a.graupel),
    );
    let psub = DepSubParams {
        g2pmi: 1.,
        precs1: 2.6,
        precs2: 9.344352544602991,
        precg1: 3.12,
        qcrmin: 1.0e-9,
    };
    let d = dep_sub(
        tape,
        DepSubInputs {
            qi: s.qi,
            qs: s.qs,
            qg: s.qg,
            rh_ice: pre.rh_ice,
            supcol: pre.supcol,
            supsat: pre.supsat_ice,
            prevp: r.prevp,
            pinud: n.pinud,
            ifsat: n.ifsat,
            n0i: pre.n0i,
            n0so: pre.n0so,
            n0go: pre.n0go,
            n0sfac: a.n0sfac,
            work1: pre.work1_ice,
            work2: pre.work2,
            precg2: pre.progb.precg2,
            ice,
            snow,
            graupel,
        },
        psub,
        dt,
    );
    r.pidep = d.pidep;
    r.psdep = d.psdep;
    r.pgdep = d.pgdep;
    r.ice_complete_sublim = d.ice_complete_sublim;
    (r.psaut, r.nsaut) = ice_aggregation(tape, s.qi, s.ni, s.t, rho, pre.supcol, dt);
    r.psevp = evaporation(
        tape,
        s.qs,
        pre.rh_w,
        pre.supcol,
        pre.n0so,
        a.n0sfac,
        pre.work1_water,
        pre.work2,
        snow,
        psub.precs1,
        tape.constant(psub.precs2),
        psub.qcrmin,
        dt,
    );
    r.pgevp = evaporation(
        tape,
        s.qg,
        pre.rh_w,
        pre.supcol,
        pre.n0go,
        tape.constant(1.),
        pre.work1_water,
        pre.work2,
        graupel,
        psub.precg1,
        pre.progb.precg2,
        psub.qcrmin,
        dt,
    );
    let d5 = enhanced_melting(
        EnhancedInputs {
            qs: s.qs,
            qg: s.qg,
            paacw: r.paacw_adj,
            psacr: r.psacr_adj,
            pgacr: r.pgacr_adj,
            n0so: pre.n0so,
            n0go: pre.n0go,
            n0sfac: a.n0sfac,
            rslope_s: a.snow.inverse_slope,
            rslope_g: a.graupel.inverse_slope,
            supcol: pre.supcol,
        },
        EnhancedParams::default(),
        dt,
    );
    r.pseml = d5.pseml;
    r.pgeml = d5.pgeml;
    r.nseml = d5.nseml;
    r.ngeml = d5.ngeml;
    r
}

// Python's composed rates retain some ungated terms at the state-update
// boundary. LC05 uses the explicit operational warm/cold branch below.
fn apply_oracle_rates<'g>(s: Layer<'g>, p: Pre<'g>, r: Rates<'g>, xls: f64, dt: f64) -> Layer<'g> {
    let cold = f64::from(p.supcol.value() >= 0.);
    let warm = 1. - cold;
    let small_rain = s.qr.value() < s.qr.constant(1.0e-4).value();
    let d2 = f64::from(small_rain && s.qs.value() < s.qs.constant(1.0e-4).value());
    let d3 = f64::from(small_rain);
    let qv = s.qv + dt * (-r.prevp - r.pinud - r.pidep - r.psdep - r.pgdep - r.psevp - r.pgevp);
    let qc = s.qc + dt * (-r.praut - r.pracw - r.piacw - 2. * r.paacw_adj - r.pmulcs - r.pmulcg);
    let qr = s.qr
        + dt * (r.praut + r.pracw + r.prevp
            - r.piacr
            - r.pgacr_adj
            - r.psacr_adj
            - r.pmulrs
            - r.pmulrg
            - r.pseml
            - r.pgeml
            + 2. * r.paacw_adj * warm);
    let qs = s.qs
        + dt * (r.psdep
            + r.psaut
            + r.paacw_adj * cold
            + r.piacr * d3
            + r.praci * d3
            + r.psacr_adj * d2
            + r.psaci
            - r.pracs * (1. - d2)
            + r.psevp
            + r.pseml);
    let qg = s.qg
        + dt * (r.pgdep
            + r.paacw_adj * cold
            + r.pgacr_adj
            + r.pracs * (1. - d2)
            + r.piacr * (1. - d3)
            + r.praci * (1. - d3)
            + r.psacr_adj * (1. - d2)
            + r.pgaci
            + r.pgevp
            + r.pgeml);
    let qi = s.qi
        + dt * (r.pinud + r.pidep + r.piacw - r.praci - r.psaci - r.pgaci - r.psaut
            + r.pmulcs
            + r.pmulrs
            + r.pmulcg
            + r.pmulrg);
    let nc = s.nc + dt * (-r.nraut - r.nccol - r.nracw - r.niacw - 2. * r.naacw);
    let rce = if r.rain_complete_evap {
        s.nr
    } else {
        s.nr.constant(0.)
    };
    let nr =
        s.nr + dt * (r.nraut - r.nrcol - r.niacr - r.nraci - r.nsacr - r.ngacr + r.nseml + r.ngeml);
    let ni_base = if r.ice_complete_sublim {
        s.ni.constant(0.)
    } else {
        s.ni
    };
    let ni = ni_base
        + dt * (r.ninud - r.nraci - r.nsaci - r.ngaci - r.niacr
            + r.nmulcs
            + r.nmulcg
            + r.nmulrs
            + r.nmulrg
            - r.nsaut);
    let rhox = p.progb.rhox.maxf(100.);
    let bg = s.bg
        + cold
            * dt
            * (r.pgdep / rhox
                + r.piacr / 1000.
                + r.praci / 500.
                + r.psacr_adj / 1000.
                + r.pracs / 100.
                + r.pgaci / 500.
                + r.paacw_adj / 1000.
                + r.pgacr_adj / 1000.)
        + warm * dt * (r.pgevp / rhox + r.pgeml / rhox);
    let cpm = p.cpm.maxf(1e-9);
    let t = s.t
        + dt * p.xl / cpm * (r.prevp + r.psevp + r.pgevp)
        + dt * xls / cpm * (r.pinud + r.pidep + r.psdep + r.pgdep)
        + dt * (xls - p.xl) / cpm
            * (r.pseml
                + r.pgeml
                + cold
                    * (r.piacr
                        + 2. * r.paacw_adj
                        + r.pmulcs
                        + r.pmulcg
                        + r.pmulrs
                        + r.pmulrg
                        + r.piacw
                        + r.pgacr_adj
                        + r.psacr_adj));
    Layer {
        t,
        qv: qv.maxf(0.),
        qc: qc.maxf(0.),
        qr: qr.maxf(0.),
        qi: qi.maxf(0.),
        qs: qs.maxf(0.),
        qg: qg.maxf(0.),
        nc: nc.maxf(0.),
        ni: ni.maxf(0.),
        nr: (nr.maxf(0.) - rce).maxf(0.),
        bg: bg.maxf(0.),
        nccn: s.nccn + rce,
    }
}

fn apply_rates<'g>(s: Layer<'g>, p: Pre<'g>, r: Rates<'g>, xls: f64, dt: f64) -> Layer<'g> {
    let cold = f64::from(p.supcol.value() >= 0.);
    let warm = 1. - cold;
    let small_rain = s.qr.value() < s.qr.constant(1.0e-4).value();
    let d2 = f64::from(small_rain && s.qs.value() < s.qs.constant(1.0e-4).value());
    let d3 = f64::from(small_rain);
    // Several collision rates are diagnosed in both temperature regimes; only
    // the appropriate source branch may apply them to the state.
    let is_cold = cold != 0.;
    let qv_rate = if is_cold {
        -r.prevp - r.psdep - r.pgdep - r.pinud - r.pidep
    } else {
        -r.prevp - r.psevp - r.pgevp
    };
    let qc_rate = if is_cold {
        -r.praut - r.pracw - r.piacw - r.paacw_adj - r.paacw_adj - r.pmulcs - r.pmulcg
    } else {
        -r.praut - r.pracw - r.paacw_adj - r.paacw_adj
    };
    let qr_rate = if is_cold {
        r.praut + r.pracw + r.prevp - r.piacr - r.pgacr_adj - r.psacr_adj - r.pmulrs - r.pmulrg
    } else {
        r.praut + r.pracw + r.prevp + r.paacw_adj + r.paacw_adj - r.pseml - r.pgeml
    };
    let qs_rate = if is_cold {
        r.psdep + r.psaut + r.paacw_adj + r.piacr * d3 + r.praci * d3 + r.psaci
            - r.pracs * (1. - d2)
            + r.psacr_adj * d2
    } else {
        r.psevp + r.pseml
    };
    let qg_rate = if is_cold {
        r.pgdep
            + r.piacr * (1. - d3)
            + r.praci * (1. - d3)
            + r.psacr_adj * (1. - d2)
            + r.pracs * (1. - d2)
            + r.pgaci
            + r.paacw_adj
            + r.pgacr_adj
    } else {
        r.pgevp + r.pgeml
    };
    let zero = s.qv.constant(0.);
    let qi_rate = if is_cold {
        -(r.psaut + r.praci + r.psaci + r.pgaci
            - r.pinud
            - r.pidep
            - r.piacw
            - r.pmulcs
            - r.pmulcg
            - r.pmulrs
            - r.pmulrg)
    } else {
        zero
    };
    let nc_rate = if is_cold {
        -r.nraut - r.nccol - r.nracw - r.niacw - r.naacw - r.naacw
    } else {
        -r.nraut - r.nccol - r.nracw - r.naacw - r.naacw
    };
    let nr_rate = if is_cold {
        r.nraut - r.nrcol - r.niacr - r.nraci - r.nsacr - r.ngacr
    } else {
        r.nraut - r.nrcol + r.nseml + r.ngeml
    };
    let ni_rate = if is_cold {
        -r.nraci - r.nsaci - r.ngaci - r.niacr + r.ninud + r.nmulcs + r.nmulcg + r.nmulrs + r.nmulrg
            - r.nsaut
    } else {
        zero
    };
    let qv = s.qv + dt * qv_rate;
    let qc = s.qc + dt * qc_rate;
    let qr = s.qr + dt * qr_rate;
    let qs = s.qs + dt * qs_rate;
    let qg = s.qg + dt * qg_rate;
    let qi = s.qi + dt * qi_rate;
    let nc = s.nc + dt * nc_rate;
    let rce = if r.rain_complete_evap { s.nr } else { zero };
    let nr = s.nr - rce + dt * nr_rate;
    let ni_base = if r.ice_complete_sublim { zero } else { s.ni };
    let ni = ni_base + dt * ni_rate;
    let rhox = p.progb.rhox.maxf(100.);
    let bg = s.bg
        + cold
            * dt
            * (r.pgdep / rhox
                + r.piacr / 1000.
                + r.praci / 500.
                + r.psacr_adj / 1000.
                + r.pracs / 100.
                + r.pgaci / 500.
                + r.paacw_adj / 1000.
                + r.pgacr_adj / 1000.)
        + warm * dt * (r.pgevp / rhox + r.pgeml / rhox);
    let cpm = p.cpm.maxf(1e-9);
    let heat = if is_cold {
        -xls * (r.psdep + r.pgdep + r.pidep + r.pinud)
            - p.xl * r.prevp
            - (xls - p.xl)
                * (r.piacr
                    + r.paacw_adj
                    + r.pmulcs
                    + r.pmulcg
                    + r.pmulrs
                    + r.pmulrg
                    + r.piacw
                    + r.paacw_adj
                    + r.pgacr_adj
                    + r.psacr_adj)
    } else {
        -p.xl * (r.prevp + r.psevp + r.pgevp) - (xls - p.xl) * (r.pseml + r.pgeml)
    };
    let t = s.t - heat / cpm * dt;
    Layer {
        t,
        qv,
        qc: qc.maxf(0.),
        qr: qr.maxf(0.),
        qi: qi.maxf(0.),
        qs: qs.maxf(0.),
        qg: qg.maxf(0.),
        nc: nc.maxf(0.),
        ni: ni.maxf(0.),
        nr: nr.maxf(0.),
        bg: bg.maxf(0.),
        nccn: s.nccn + rce,
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;
    use crate::autodiff::Precision;
    fn cold_ice_case<'g>(tape: &'g Tape, number: Var<'g>) -> Layer<'g> {
        let z = tape.constant(0.);
        Layer {
            t: tape.constant(250.),
            qv: z,
            qc: z,
            qr: z,
            qi: tape.input(0.001),
            qs: tape.constant(1.0e-5),
            qg: z,
            nccn: z,
            nc: z,
            ni: number,
            nr: z,
            bg: z,
        }
    }

    #[test]
    fn paired_volume_uses_progb_at_zero_and_trace_graupel_mass() {
        for precision in [Precision::F32, Precision::F64] {
            let tape = Tape::new(precision);
            let z = tape.constant(0.);
            let empty = Layer {
                bg: tape.input(0.),
                qi: z,
                qs: z,
                ..cold_ice_case(&tape, z)
            };
            let rho = tape.constant(1.);
            let pressure = tape.constant(100_000.);
            let out = advance_layer(&tape, empty, rho, pressure, true, Some(10.), 20.);
            assert_eq!(out.bg.value(), 0.);
            assert_eq!(tape.vjp(&[(out.bg, 1.)], &[empty.bg]).unwrap(), [1.]);

            // Trace volume alone activates ProgB and projects subthreshold
            // mass using the active density limit.
            let trace = Layer {
                qg: tape.input(5e-10),
                bg: tape.input(1e-11),
                ..empty
            };
            let density_limited =
                crate::progb::progb_param(trace.qg, trace.bg, crate::progb::ProgBParams::default())
                    .bg;
            let paired =
                reclamp_volume(trace, density_limited, ProcessReference::Lc05Paired, false);
            let oracle = reclamp_volume(
                trace,
                density_limited,
                ProcessReference::PythonOracle,
                false,
            );
            assert_eq!(paired.bg.value(), density_limited.value());
            assert!(paired.bg.value() > 0.);
            assert_eq!(oracle.bg.value(), 0.);
            assert_eq!(
                tape.vjp(&[(paired.bg, 1.)], &[trace.qg, trace.bg]).unwrap(),
                [tape.constant(0.01).value(), 0.]
            );
        }
    }

    #[test]
    fn paired_applied_transfer_rates_balance_each_water_donor_and_receiver() {
        fn total_water(s: Layer<'_>) -> Var<'_> {
            s.qv + s.qc + s.qr + s.qi + s.qs + s.qg
        }

        for (temperature, rain, snow) in [
            (280., 5e-5, 5e-5),
            (250., 5e-5, 5e-5),
            (250., 5e-5, 2e-4),
            (250., 2e-4, 5e-5),
        ] {
            let tape = Tape::new(Precision::F64);
            let c = |v| tape.constant(v);
            let state = Layer {
                t: c(temperature),
                qv: c(1e-3),
                qc: c(1e-3),
                qr: c(rain),
                qi: c(1e-3),
                qs: c(snow),
                qg: c(1e-3),
                nc: c(2e8),
                ni: c(300.),
                nr: c(3e4),
                nccn: c(3e8),
                bg: c(1e-3 / 400.),
            };
            let pre = diagnose_layer(&tape, state, c(1.), c(90_000.), true, 10.);
            let before = total_water(state).value();
            macro_rules! check_rates {
                ($($rate:ident),+ $(,)?) => {
                    $(
                        let mut rates = Rates::zero(&tape);
                        rates.$rate = tape.input(1e-8);
                        let after = total_water(apply_rates(state, pre, rates, 2.85e6, 20.));
                        assert!((after.value() - before).abs() < 2e-18,
                                "{} water ledger at {temperature} K", stringify!($rate));
                        assert_eq!(tape.vjp(&[(after, 1.)], &[rates.$rate]).unwrap(), [0.],
                                   "{} total-water derivative at {temperature} K", stringify!($rate));
                    )+
                };
            }
            // Isolate each signed applied mass rate before donor or positivity
            // limiters are active. Include both rain/snow routing decisions.
            check_rates!(
                praut, pracw, prevp, paacw_adj, piacw, pmulcs, pmulcg, piacr, pgacr_adj, psacr_adj,
                pmulrs, pmulrg, psdep, psaut, praci, psaci, pracs, pgdep, pgaci, pinud, pidep,
                psevp, pgevp, pseml, pgeml,
            );
        }
    }

    #[test]
    fn paired_picons_transfers_cold_zero_number_ice_mass_and_tangent() {
        let tape = Tape::new(Precision::F64);
        let state = cold_ice_case(&tape, tape.input(0.));
        let rho = tape.constant(1.);
        let params = CleanupParams::default();
        let paired = reclassify_ice(state, rho, &params, ProcessReference::Lc05Paired);
        let oracle = reclassify_ice(state, rho, &params, ProcessReference::PythonOracle);
        assert_eq!(paired.qs.value(), state.qs.value() + state.qi.value());
        assert_eq!(paired.qi.value(), 0.);
        assert_eq!(oracle.qi.value(), state.qi.value());
        assert_eq!(oracle.qs.value(), state.qs.value());
        assert_eq!(
            tape.jvp(&[(state.qi, 1.)], &[paired.qs, paired.qi])
                .unwrap(),
            [1., 0.]
        );
    }

    #[test]
    fn paired_final_ice_snap_uses_local_number_floor() {
        let tape = Tape::new(Precision::F64);
        let rho = tape.constant(1.);
        let params = CleanupParams::default();
        let state = cold_ice_case(&tape, tape.input(5.));
        let paired = limit_numbers(state, rho, Some(10.), &params, ProcessReference::Lc05Paired);
        let oracle = limit_numbers(
            state,
            rho,
            Some(10.),
            &params,
            ProcessReference::PythonOracle,
        );
        assert_eq!(paired.ni.value(), 5.);
        let snapped = 0.001 * 9080_f64.powf(3.) / 1570.79638671875;
        assert_eq!(oracle.ni.value(), snapped);
        assert_eq!(tape.vjp(&[(paired.ni, 1.)], &[state.ni]).unwrap(), [1.]);
        let at_floor = cold_ice_case(&tape, tape.input(10.));
        let paired = limit_numbers(
            at_floor,
            rho,
            Some(10.),
            &params,
            ProcessReference::Lc05Paired,
        );
        assert_eq!(paired.ni.value(), snapped);
    }

    #[test]
    fn warm_state_ignores_cold_only_diagnosed_rates() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let s = Layer {
            t: c(280.),
            qv: c(0.01),
            qc: c(0.01),
            qr: c(0.01),
            qi: c(0.01),
            qs: c(0.01),
            qg: c(0.01),
            nccn: c(10.),
            nc: c(10.),
            ni: c(10.),
            nr: c(10.),
            bg: c(0.001),
        };
        let pre = diagnose_layer(&tape, s, c(1.), c(90000.), false, 10.);
        let mut r = Rates::zero(&tape);
        r.piacr = tape.input(0.001);
        r.praci = c(0.001);
        r.psaci = c(0.001);
        r.pgaci = c(0.001);
        r.psacr_adj = c(0.001);
        r.pgacr_adj = c(0.001);
        r.pinud = c(0.001);
        r.niacr = c(1.);
        r.nsacr = c(1.);
        r.ngacr = c(1.);
        let out = apply_rates(s, pre, r, 2.85e6, 1.);
        for (actual, expected) in [
            (out.t, s.t),
            (out.qv, s.qv),
            (out.qr, s.qr),
            (out.qi, s.qi),
            (out.qs, s.qs),
            (out.qg, s.qg),
            (out.nr, s.nr),
            (out.ni, s.ni),
        ] {
            assert_eq!(actual.value(), expected.value());
        }
        assert_eq!(
            tape.jvp(&[(r.piacr, 1.)], &[out.qr, out.qg, out.t])
                .unwrap(),
            vec![0., 0., 0.]
        );
    }
    #[test]
    fn rain_evaporation_zeroes_base_before_new_number_sources() {
        let tape = Tape::new(Precision::F64);
        let c = |v| tape.constant(v);
        let s = Layer {
            t: c(280.),
            qv: c(0.01),
            qc: c(0.01),
            qr: c(0.01),
            qi: c(0.),
            qs: c(0.),
            qg: c(0.),
            nccn: c(10.),
            nc: c(10.),
            ni: c(0.),
            nr: c(10.),
            bg: c(0.),
        };
        let pre = diagnose_layer(&tape, s, c(1.), c(90000.), false, 10.);
        let mut r = Rates::zero(&tape);
        r.rain_complete_evap = true;
        r.nraut = c(2.);
        let out = apply_rates(s, pre, r, 2.85e6, 1.);
        assert_eq!(out.nr.value(), 2.);
        assert_eq!(out.nccn.value(), 20.);
    }
}
