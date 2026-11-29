use kdm6ad::autodiff::{GraphMode, Precision, Tape};
use kdm6ad::layout::STATE_FIELDS;
use kdm6ad::runtime::{kdm6_step, Options};
use kdm6ad::stages::Fields;

struct Case<'a> {
    name: &'a str,
    rows: Vec<Vec<f64>>,
}
fn reference_columns() -> Vec<Case<'static>> {
    let mut cases: Vec<Case<'static>> = Vec::new();
    for line in include_str!("fixtures/kdm6_oracle_f64.txt").lines() {
        if let Some(name) = line.strip_prefix("@ ") {
            cases.push(Case {
                name,
                rows: Vec::new(),
            });
        } else if !line.starts_with('#') {
            let nums: Vec<_> = line
                .split_whitespace()
                .map(|text| text.parse::<f64>().unwrap())
                .collect();
            assert_eq!(nums.len(), 28);
            cases.last_mut().unwrap().rows.push(nums);
        }
    }
    cases
}

fn fields<'g>(tape: &'g Tape, rows: &[Vec<f64>], shift: f64) -> (Fields<'g, 12>, Fields<'g, 4>) {
    let s = std::array::from_fn(|i| {
        rows.iter()
            .enumerate()
            .map(|(k, r)| tape.input(r[i] + if i == 0 && k == 0 { shift } else { 0. }))
            .collect()
    });
    let f = std::array::from_fn(|i| {
        rows.iter()
            .enumerate()
            .map(|(k, r)| tape.input(r[12 + i] + if i == 0 && k == 1 { 0.1 * shift } else { 0. }))
            .collect()
    });
    (s, f)
}

#[test]
fn full_forward_comparison_to_f64_oracle_on_dry_warm_and_mixed_columns() {
    for c in reference_columns() {
        let tape = Tape::with_mode(Precision::F64, GraphMode::ValueOnly);
        let (s, f) = fields(&tape, &c.rows, 0.);
        let y = kdm6_step(&tape, &s, &f, 20., Options::default()).unwrap();
        assert_eq!(tape.node_count(), 0);
        for (i, field) in y.column.state.iter().enumerate() {
            for (k, v) in field.iter().enumerate() {
                let r = c.rows[k][16 + i];
                let limit = 2.0e-6 * r.abs() + 1.0e-12;
                if c.name == "dry" {
                    assert_eq!(v.value(), r);
                } else {
                    assert!(
                        (v.value() - r).abs() <= limit,
                        "{} {} level {}: {} != {r}",
                        c.name,
                        STATE_FIELDS[i],
                        k + 1,
                        v.value()
                    );
                }
            }
        }
    }
}

#[test]
fn full_forward_and_reverse_pair_match_an_independent_directional_difference() {
    let c = reference_columns().remove(0);
    let tape = Tape::new(Precision::F64);
    let (s, f) = fields(&tape, &c.rows, 0.);
    let y = kdm6_step(&tape, &s, &f, 20., Options::default())
        .unwrap()
        .column;
    let inputs = [s[0][0], f[0][1]];
    let outputs = [y.state[1][0], y.state[0][1], y.total_export];
    let coeff = [0.3, 0.002, 0.8];
    let push = tape
        .jvp(&[(inputs[0], 1.), (inputs[1], 0.1)], &outputs)
        .unwrap();
    let weighted: Vec<_> = outputs.into_iter().zip(coeff).collect();
    let pull = tape.vjp(&weighted, &inputs).unwrap();
    let objective = |eps| {
        let t = Tape::with_mode(Precision::F64, GraphMode::ValueOnly);
        let (s, f) = fields(&t, &c.rows, eps);
        let y = kdm6_step(&t, &s, &f, 20., Options::default())
            .unwrap()
            .column;
        coeff[0] * y.state[1][0].value()
            + coeff[1] * y.state[0][1].value()
            + coeff[2] * y.total_export.value()
    };
    let fd = (objective(1.0e-4) - objective(-1.0e-4)) / 2.0e-4;
    let jvp = push.into_iter().zip(coeff).map(|(a, b)| a * b).sum::<f64>();
    assert!((jvp - (pull[0] + 0.1 * pull[1])).abs() < 2.0e-11);
    assert!((fd - jvp).abs() < 2.0e-8, "independent FD {fd}; JVP {jvp}");
}

#[test]
fn zero_duration_preserves_all_input_values_and_their_graph() {
    let c = reference_columns().remove(0);
    let tape = Tape::new(Precision::F32);
    let (s, f) = fields(&tape, &c.rows, 0.);
    let y = kdm6_step(&tape, &s, &f, 0., Options::default()).unwrap();
    assert_eq!(y.cloud_intervals, 0);
    assert_eq!(y.column.total_export.value(), 0.);
    for (input, output) in s.iter().flatten().zip(y.column.state.iter().flatten()) {
        assert_eq!(input.value().to_bits(), output.value().to_bits());
    }
    assert_eq!(
        tape.jvp(&[(s[0][0], 1.)], &[y.column.state[0][0]]).unwrap(),
        [1.]
    );
}
