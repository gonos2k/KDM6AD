//! Synthetic F64 reproductions for the Rust science audit.
//!
//! Run with `cargo run --manifest-path rust/Cargo.toml --example independent_audit`.

use kdm6ad::autodiff::{GraphMode, Precision, Tape, Var};
use kdm6ad::runtime::{kdm6_step, Options};
use kdm6ad::satadj::{saturation_adjustment, SatAdjParams};
use kdm6ad::sedimentation::NumberCoordinate;
use kdm6ad::stages::{SedimentationPolicy, StageOutput};
use kdm6ad::thermo::{compute_qs_ice, compute_qs_water, ThermoParams};

fn forcing(t: f64, p: f64, qv: f64, dz: f64) -> [f64; 4] {
    let dry_density = p / (287.05 * t * (1. + qv / 0.62198));
    [dry_density, (p / 100_000.).powf(2. / 7.), p, dz]
}

fn step<'g>(
    tape: &'g Tape,
    state: [f64; 12],
    force: [f64; 4],
    dt: f64,
    options: Options,
) -> StageOutput<'g> {
    kdm6_step(
        tape,
        &state.map(|x| vec![tape.constant(x)]),
        &force.map(|x| vec![tape.constant(x)]),
        dt,
        options,
    )
    .unwrap()
    .column
}

fn legacy_bottom_ice(tape: &Tape, paired: Options) {
    let (t, p) = (250., 80_000.);
    let qv = compute_qs_ice(tape.constant(t), tape.constant(p), &ThermoParams::default()).value();
    let f = forcing(t, p, qv, 100.);
    let qi = 0.001;
    let s = [t / f[1], qv, 0., 0., qi, 0., 0., 5e8, 0., 2e4, 0., 0.];
    let legacy = step(tape, s, f, 20., Options::default());
    let paired = step(tape, s, f, 20., paired);
    let inventory = qi * f[0] * f[3];
    let export = legacy.snow_ice_export.value();
    let excess = export - inventory;
    println!(
        "legacy bottom ice (kg m^-2)  initial ice={inventory:+.9e}  snow+ice export={export:+.9e}  excess={excess:+.9e}  paired snow+ice export={:+.9e}",
        paired.snow_ice_export.value(),
    );
}

fn paired_water(tape: &Tape, paired: Options) {
    let f = forcing(268., 70_000., 0.005, 500.);
    let th = 268. / f[1];
    let s = [
        th, 5e-3, 1e-4, 2e-3, 1e-3, 2e-3, 1e-3, 5e8, 1e8, 2e4, 4e4, 2e-6,
    ];
    let y = step(tape, s, f, 60., paired);
    // Independent ledger: vapor and all five condensates, with fixed dry-air mass.
    let water_change: f64 = (1..7).map(|i| y.state[i][0].value() - s[i]).sum();
    let residual = water_change * f[0] * f[3] + y.total_export.value();
    println!("paired mixed-phase column water residual (kg m^-2)  {residual:+.9e}");
}

fn cloudy_saturation() {
    const QSAT: f64 = 0.005;
    fn rate(tape: &Tape, shift: f64) -> (Var<'_>, Var<'_>) {
        let qv = tape.input(QSAT + shift);
        let c = |v| tape.constant(v);
        let rate = saturation_adjustment(
            tape,
            c(250.),
            qv,
            c(0.001),
            c(QSAT),
            c(2.5e6),
            c(1000.),
            &SatAdjParams::default(),
            16.,
        );
        (rate, qv)
    }
    let tape = Tape::new(Precision::F64);
    let (at, qv) = rate(&tape, 0.);
    let jvp = tape.jvp(&[(qv, 1.)], &[at]).unwrap()[0];
    let vjp = tape.vjp(&[(at, 1.)], &[qv]).unwrap()[0];
    let primal = Tape::with_mode(Precision::F64, GraphMode::ValueOnly);
    let value = |shift| rate(&primal, shift).0.value();
    let h = 1e-5;
    let left = (value(0.) - value(-h)) / h;
    let right = (value(h) - value(0.)) / h;
    println!(
        "cloudy saturation d(rate)/d(qv) (s^-1)  JVP={jvp:+.9e}  VJP={vjp:+.9e}  left FD={left:+.9e}  right FD={right:+.9e}  h={h:.1e}"
    );
}

fn rain_number_coordinate(tape: &Tape, paired: Options) {
    let (t, p) = (283., 65_000.);
    let qv = compute_qs_water(tape.constant(t), tape.constant(p), &ThermoParams::default()).value();
    let f = forcing(t, p, qv, 400.);
    let th = t / f[1];
    let mut s = [th, qv, 0., 1e-3, 0., 0., 0., 5e8, 0., 0., 3e4, 0.];
    let volume = step(tape, s, f, 20., paired).rain_export.value();
    // Convert the populated number fields (CCN and rain) from m^-3 to kg^-1.
    s[7] /= f[0];
    s[10] /= f[0];
    let per_mass = Options {
        number_coordinate: NumberCoordinate::PerDryMass,
        ..paired
    };
    let mass = step(tape, s, f, 20., per_mass).rain_export.value();
    let change = 100. * (mass - volume) / volume;
    println!(
        "paired rain export (kg m^-2)  per volume={volume:+.9e}  per dry mass={mass:+.9e}  relative change={change:+.6}%"
    );
}

fn main() {
    let tape = Tape::with_mode(Precision::F64, GraphMode::ValueOnly);
    let paired = Options {
        sedimentation: SedimentationPolicy::ConservativeNormalized,
        ..Options::default()
    };
    legacy_bottom_ice(&tape, paired);
    paired_water(&tape, paired);
    cloudy_saturation();
    rain_number_coordinate(&tape, paired);
}
