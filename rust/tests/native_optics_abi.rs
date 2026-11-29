use kdm6ad::optics_ffi::{kdm6_rust_native_optics_v1, OpticsArgsV1};
use std::mem::size_of;
use std::ptr::null;

#[test]
fn native_only_clear_column_can_reuse_profile_for_pullback() {
    let levels = 2;
    let values = [
        4., 12., // THM perturbation
        0.010, 0.002, // QV
        90_000., 70_000., // native pressure
        0., 0., // QC
        0., 0., // QI
        0., 0., // QS
        0., 0., // NC
        0., 0., // NI
        1., 0.8, // dry-air density
        0., 0.5, // FNM
        0., 0.5, // FNP
        0., 9800., 19_600., // interface geopotential
    ];
    let mut profile = [f64::NAN; 19];
    let mut call = OpticsArgsV1 {
        struct_size: size_of::<OpticsArgsV1>() as u32,
        version: 1,
        levels,
        ref_levels: 0,
        upper_count: 0,
        alpha: 1.608,
        t0: 300.,
        kappa: 2. / 7.,
        p0: 100_000.,
        g: 9.8,
        xland: 1.,
        ncmin_land: 10.,
        ncmin_sea: 10.,
        input: values.as_ptr(),
        input_len: values.len(),
        seed: null(),
        seed_len: 0,
        profile: profile.as_mut_ptr(),
        profile_len: profile.len(),
        gradient: std::ptr::null_mut(),
        gradient_len: 0,
    };
    assert_eq!(unsafe { kdm6_rust_native_optics_v1(&call) }, 0);
    assert_eq!(profile[4..6], [700., 900.]);
    assert_eq!(profile[7], 800.);
    assert!((profile[8] - 1000.).abs() < 1e-12);
    assert!(profile[9..13]
        .iter()
        .chain(&profile[17..19])
        .all(|&x| x == 0.));
    assert!(profile[13..17].iter().all(|&x| x.is_finite() && x > 0.));

    let primal = profile;
    let mut gradient = [f64::NAN; 14];
    let mut seed = [0.; 19];
    seed[0] = 1.; // Top temperature, maps to the second bottom-first state word.
    call.seed = seed.as_ptr();
    call.seed_len = seed.len();
    call.gradient = gradient.as_mut_ptr();
    call.gradient_len = gradient.len();
    assert_eq!(unsafe { kdm6_rust_native_optics_v1(&call) }, 0);
    assert_eq!(profile.map(f64::to_bits), primal.map(f64::to_bits));
    let expected_thm = 0.7_f64.powf(call.kappa) / (1. + call.alpha * values[3]);
    let expected_qv = -primal[0] * call.alpha / (1. + call.alpha * values[3]);
    assert!((gradient[1] - expected_thm).abs() < 1e-14);
    assert!((gradient[3] - expected_qv).abs() < 1e-12);
    assert!(gradient
        .iter()
        .enumerate()
        .all(|(i, &x)| i == 1 || i == 3 || x == 0.));

    call.seed_len -= 1;
    assert_eq!(unsafe { kdm6_rust_native_optics_v1(&call) }, -1);
    assert_eq!(profile.map(f64::to_bits), primal.map(f64::to_bits));
}
