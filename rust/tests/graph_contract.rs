use kdm6ad::autodiff::{GraphError, GraphMode, Precision, Tape};
use kdm6ad::layout::NativeGrid;
use kdm6ad::tensor::Tensor;

#[test]
fn precision_applies_to_primal_tangent_and_cotangent_accumulation() {
    let n = 16_777_216.;
    for (precision, expected) in [(Precision::F32, n), (Precision::F64, n + 1.)] {
        let tape = Tape::new(precision);
        let x = tape.input(1.);
        let y = x * n + x;
        assert_eq!(y.value(), expected);
        assert_eq!(tape.jvp(&[(x, 1.)], &[y]).unwrap(), [expected]);
        assert_eq!(tape.vjp(&[(y, 1.)], &[x]).unwrap(), [expected]);
    }
}

#[test]
fn recording_and_precision_are_independent() {
    for precision in [Precision::F32, Precision::F64] {
        let tape = Tape::with_mode(precision, GraphMode::ValueOnly);
        let x = tape.input(1.5);
        let y = x.powf(2.) + 1.;
        assert_eq!(y.value(), 3.25);
        assert_eq!(tape.node_count(), 0);
        assert_eq!(tape.vjp(&[(y, 1.)], &[x]), Err(GraphError::ValueOnly));
    }
    let tape = Tape::new(Precision::F64);
    let other = Tape::new(Precision::F64);
    let x = tape.input(1.);
    let y = other.input(2.);
    assert_eq!(tape.jvp(&[(x, 1.)], &[y]), Err(GraphError::ForeignValue));
    assert_eq!(
        tape.jvp(&[(x * x, 1.)], &[x]),
        Err(GraphError::SeedIsNotInput)
    );
}

#[test]
fn branch_ties_and_clamp_boundaries_follow_distinct_rules() {
    let tape = Tape::new(Precision::F64);
    let x = tape.input(2.);
    let y = tape.input(2.);
    let a = x.max(y);
    let b = x.clamp(2., 4.);
    assert_eq!(tape.vjp(&[(a, 1.)], &[x, y]).unwrap(), [0.5, 0.5]);
    assert_eq!(tape.vjp(&[(b, 1.)], &[x]).unwrap(), [1.]);
    assert_eq!(tape.vjp(&[(x.maxf(2.), 1.)], &[x]).unwrap(), [1.]);
}

#[test]
fn broadcast_gather_and_dynamic_branch_keep_the_tape() {
    let tape = Tape::new(Precision::F64);
    let a = Tensor::from_values(&tape, &[2, 1], &[1., 2.], true).unwrap();
    let b = Tensor::from_values(&tape, &[3], &[2., 3., 4.], true).unwrap();
    let c = a.zip_map(&b, |x, y| x * y).unwrap();
    assert_eq!(c.shape(), &[2, 3]);
    assert_eq!(c.values(), [2., 3., 4., 4., 6., 8.]);
    assert_eq!(
        c.clone().permute(&[1, 0]).unwrap().values(),
        [2., 4., 3., 6., 4., 8.]
    );
    let first = c.index_select(0, &[0, 0]).unwrap().sum_axis(1).unwrap();
    let second = c.index_select(0, &[1, 1]).unwrap().sum_axis(1).unwrap();
    let y = Tensor::select(&[true, false], &first, &second)
        .unwrap()
        .sum();
    assert_eq!(y.value(), 27.);
    assert_eq!(tape.vjp(&[(y, 1.)], a.vars()).unwrap(), [9., 9.]);
    assert_eq!(tape.vjp(&[(y, 1.)], b.vars()).unwrap(), [3., 3., 3.]);
    assert_eq!(
        tape.jvp(&[(a.vars()[0], 2.), (a.vars()[1], 3.)], &[y])
            .unwrap(),
        [45.]
    );
}

#[test]
fn native_layout_roundtrips_without_narrowing() {
    let g = NativeGrid::new(2, 3, 2).unwrap();
    let file = [0, 1, 10, 11, 20, 21, 100, 101, 110, 111, 120, 121];
    let batch = g.pack(&file).unwrap();
    assert_eq!(batch, [0, 10, 20, 100, 110, 120, 1, 11, 21, 101, 111, 121]);
    assert_eq!(g.unpack(&batch).unwrap(), file);
    assert!(g.pack(&file[..11]).is_err());
}

#[test]
fn arbitrary_external_jacobian_composes_with_fixed_observation_cost() {
    use kdm6ad::observation::{bind_radiance, fixed_huber};
    let tape = Tape::new(Precision::F64);
    let a = tape.input(2.);
    let b = tape.input(3.);
    let c = tape.input(4.);
    let x = [a * 2., a + b, c * c];
    let bt = bind_radiance(&tape, &x, &[270.5, 272.], &[0.2, 0.3, 0.1, 1., 4., 5.]).unwrap();
    assert_eq!(
        bt.iter().map(|v| v.value()).collect::<Vec<_>>(),
        [270.5, 272.]
    );
    let cost = fixed_huber(&tape, &bt, &[270., f64::NAN], &[true, false], 1.).unwrap();
    assert_eq!(cost.value(), 0.125);
    let pull = tape.vjp(&[(cost, 1.)], &[a, b, c]).unwrap();
    for (actual, expected) in pull.iter().zip([0.35, 0.15, 0.4]) {
        assert!((actual - expected).abs() < 1e-14);
    }
    let dot = tape.jvp(&[(a, 3.), (b, -2.), (c, 1.)], &[cost]).unwrap()[0];
    assert!((dot - 1.15).abs() < 1e-14);
}
