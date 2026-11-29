use kdm6ad::autodiff::{GraphMode, Precision, Tape};
use kdm6ad::sedimentation::NumberCoordinate;
use kdm6ad::stages::{sediment_and_activate, Fields};

fn sample(tape: &Tape, shift: f64) -> (Fields<'_, 12>, Fields<'_, 4>) {
    let data = [
        [295. + shift, 292.],
        [0.0145, 0.0065],
        [0.00015, 0.00003],
        [0.0002, 0.0004],
        [0., 0.00008],
        [0., 0.00003],
        [0., 0.00006],
        [6e8, 5e8],
        [1e8, 7e7],
        [0., 5e4],
        [3e4, 5e4],
        [0., 2e-7],
    ];
    let forcing = [
        [1.15, 0.97 + 0.1 * shift],
        [0.98, 0.92],
        [95e3, 79e3],
        [180., 230.],
    ];
    (
        data.map(|field| field.map(|v| tape.input(v)).to_vec()),
        forcing.map(|field| field.map(|v| tape.input(v)).to_vec()),
    )
}

#[test]
fn selected_physics_stages_conserve_water_and_are_differentiable() {
    let tape = Tape::new(Precision::F64);
    let (s, f) = sample(&tape, 0.);
    let r = sediment_and_activate(&tape, &s, &f, 20., NumberCoordinate::PerVolume).unwrap();
    assert!(r.total_export.value() > 0.);
    assert!(r.water_residual.value().abs() < 5e-14);
    let x = [s[0][0], f[0][1]];
    let y = [r.state[1][0], r.total_export];
    let tangent = tape.jvp(&[(x[0], 1.), (x[1], 0.1)], &y).unwrap();
    let bar = tape.vjp(&[(y[0], 0.4), (y[1], 0.7)], &x).unwrap();
    let fd_value = |shift| {
        let tape = Tape::with_mode(Precision::F64, GraphMode::ValueOnly);
        let (s, f) = sample(&tape, shift);
        let r = sediment_and_activate(&tape, &s, &f, 20., NumberCoordinate::PerVolume).unwrap();
        assert_eq!(tape.node_count(), 0);
        0.4 * r.state[1][0].value() + 0.7 * r.total_export.value()
    };
    let expected = (fd_value(1e-4) - fd_value(-1e-4)) / 2e-4;
    let dot = 0.4 * tangent[0] + 0.7 * tangent[1];
    assert!((dot - (bar[0] + 0.1 * bar[1])).abs() < 2e-12);
    assert!((expected - dot).abs() < 5e-9, "FD={expected} JVP={dot}");
}

#[test]
fn f32_selected_physics_runs_without_building_a_graph() {
    let tape = Tape::with_mode(Precision::F32, GraphMode::ValueOnly);
    let (s, f) = sample(&tape, 0.);
    let result = sediment_and_activate(&tape, &s, &f, 20., NumberCoordinate::PerVolume).unwrap();
    assert_eq!(tape.node_count(), 0);
    assert!(result.total_export.value().is_finite());
    assert!(result.water_residual.value().abs() < 1e-6);
    for value in result.state.iter().flatten() {
        assert_eq!(value.value(), value.value() as f32 as f64);
    }
}
