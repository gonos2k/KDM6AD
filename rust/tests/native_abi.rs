use kdm6ad::ffi::{kdm6_rust_eval_v1, ArgsV1};
use std::mem::size_of;
use std::ptr::{null, null_mut};

#[test]
fn fortran_grid_modes_use_owned_outputs_and_check_buffer_lengths() {
    let n = 4;
    let state: Vec<_> = [
        295., 0.0145, 0.00015, 0.0002, 0., 0., 0., 6e8, 1e8, 0., 3e4, 0.,
    ]
    .iter()
    .flat_map(|&x| [x; 4])
    .collect();
    let forcing: Vec<_> = [1.15, 0.98, 95e3, 180.]
        .iter()
        .flat_map(|&x| [x; 4])
        .collect();
    let xland = [1., 2.];
    let mut values = vec![-1.; 12 * n];
    let mut precip = vec![-1.; 6];
    let mut args = ArgsV1 {
        struct_size: size_of::<ArgsV1>() as u32,
        version: 1,
        im: 2,
        levels: 2,
        jm: 1,
        dt: 20.,
        ncmin_land: 10.,
        ncmin_sea: 10.,
        precision: 2,
        mode: 0,
        sedimentation: 2,
        number_coordinate: 0,
        state: state.as_ptr(),
        state_len: state.len(),
        forcing: forcing.as_ptr(),
        forcing_len: forcing.len(),
        xland: xland.as_ptr(),
        xland_len: xland.len(),
        seed: null(),
        seed_len: 0,
        output: values.as_mut_ptr(),
        output_len: values.len(),
        sensitivity: null_mut(),
        sensitivity_len: 0,
        precipitation: precip.as_mut_ptr(),
        precipitation_len: precip.len(),
    };
    args.output_len -= 1;
    assert_eq!(unsafe { kdm6_rust_eval_v1(&args) }, -1);
    assert!(values.iter().chain(&precip).all(|&x| x == -1.));
    args.output_len += 1;
    assert_eq!(unsafe { kdm6_rust_eval_v1(&args) }, 0);
    assert!(values.iter().all(|&x| x >= 0.));
    assert!(precip[0] > 0. && precip[1] > 0.);
    let original = values.clone();
    let mut x = vec![0.; 16 * n];
    x[0] = 1.0;
    x[13 * n + 2] = 0.1;
    let mut ds = vec![0.; 12 * n];
    args.mode = 1;
    args.seed = x.as_ptr();
    args.seed_len = x.len();
    args.sensitivity = ds.as_mut_ptr();
    args.sensitivity_len = ds.len();
    assert_eq!(unsafe { kdm6_rust_eval_v1(&args) }, 0);
    assert_eq!(values, original);
    let mut b = vec![0.; 12 * n];
    b[n] = 0.1;
    b[2] = 0.7;
    let mut dx = vec![0.; 16 * n];
    args.mode = 2;
    args.seed = b.as_ptr();
    args.seed_len = b.len();
    args.sensitivity = dx.as_mut_ptr();
    args.sensitivity_len = dx.len();
    assert_eq!(unsafe { kdm6_rust_eval_v1(&args) }, 0);
    assert_eq!(values, original);
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    assert!((dot(&ds, &b) - dot(&x, &dx)).abs() < 1e-12);
}
