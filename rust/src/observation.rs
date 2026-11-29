//! First-order bridge for precomputed radiance/brightness-temperature Jacobians.

use crate::autodiff::{Tape, Var};

/// Bind an external evaluation (such as RTTOV K) to the current graph.
/// Jacobian rows are flattened in observation-major order. Profile variables
/// must be the same variables at which the caller evaluated the Jacobian.
pub fn bind_radiance<'g>(
    tape: &'g Tape,
    profile: &[Var<'g>],
    brightness_temperature: &[f64],
    jacobian: &[f64],
) -> Result<Vec<Var<'g>>, String> {
    if profile.is_empty()
        || brightness_temperature.len().checked_mul(profile.len()) != Some(jacobian.len())
    {
        return Err("radiance Jacobian must be [brightness_temperature, profile]".into());
    }
    if brightness_temperature
        .iter()
        .chain(jacobian)
        .any(|v| !v.is_finite())
    {
        return Err("radiance values and Jacobian must be finite".into());
    }
    brightness_temperature
        .iter()
        .zip(jacobian.chunks_exact(profile.len()))
        .map(|(&primal, row)| {
            let partials: Vec<_> = profile.iter().copied().zip(row.iter().copied()).collect();
            tape.linearized_output(primal, &partials)
                .map_err(|e| e.to_string())
        })
        .collect()
}

/// Mean Huber cost with fixed support. The caller selects the support once
/// per observation slot and checks validity through the actual operator.
pub fn fixed_huber<'g>(
    tape: &'g Tape,
    simulated: &[Var<'g>],
    observed: &[f64],
    mask: &[bool],
    delta: f64,
) -> Result<Var<'g>, String> {
    let delta = tape.constant(delta).value();
    if simulated.len() != observed.len()
        || simulated.len() != mask.len()
        || !delta.is_finite()
        || delta <= 0.
    {
        return Err("Huber loss needs aligned observations, support and positive delta".into());
    }
    let mut count = 0;
    let mut sum = tape.constant(0.);
    for ((&model, &measurement), &use_value) in simulated.iter().zip(observed).zip(mask) {
        if !use_value {
            continue;
        }
        if !tape.owns(model) || !model.value().is_finite() || !measurement.is_finite() {
            return Err(
                "all fixed observations need finite measurements and same-tape predictions".into(),
            );
        }
        let residual = model - measurement;
        let term = if residual.value().abs() <= delta {
            0.5 * residual * residual
        } else {
            delta * (residual.abs() - 0.5 * delta)
        };
        sum = sum + term;
        count += 1;
    }
    if count == 0 {
        return Err("Huber loss has no fixed observations".into());
    }
    Ok(sum / count as f64)
}

/// Pull back a fixed-support Huber cost through one column's external RTTOV K.
/// Each K row contains all profile values for one channel. Normalization uses
/// the original full-batch support count, not the count in this column.
pub fn rttov_k_pullback(
    simulated: &[f64],
    observed: &[f64],
    admitted: &[u8],
    total_support: usize,
    k: &[f64],
    profile_words: usize,
) -> Result<Vec<f64>, String> {
    let channels = simulated.len();
    if channels == 0
        || profile_words == 0
        || observed.len() != channels
        || admitted.len() != channels
        || channels.checked_mul(profile_words) != Some(k.len())
        || total_support == 0
        || admitted.iter().any(|&x| x > 1)
        || admitted.iter().filter(|&&x| x != 0).count() > total_support
    {
        return Err("invalid fixed-support RTTOV K dimensions".into());
    }
    let mut seed = vec![0.; profile_words];
    let scale = 1. / total_support as f64;
    for i in 0..channels {
        if admitted[i] == 0 {
            continue;
        }
        let departure = simulated[i] - observed[i];
        let row = &k[i * profile_words..(i + 1) * profile_words];
        if !departure.is_finite() || row.iter().any(|p| !p.is_finite()) {
            return Err("nonfinite RTTOV K or departure on fixed support".into());
        }
        let bar = departure.clamp(-1., 1.) * scale;
        for (slot, &coefficient) in seed.iter_mut().zip(row) {
            *slot += bar * coefficient;
        }
    }
    if seed.iter().any(|value| !value.is_finite()) {
        return Err("nonfinite RTTOV profile pullback".into());
    }
    Ok(seed)
}

#[cfg(test)]
mod rttov_tests {
    use super::rttov_k_pullback;

    #[test]
    fn rttov_pullback_preserves_global_support_and_excludes_masked_rows() {
        let seed = rttov_k_pullback(
            &[271., 273., f64::NAN],
            &[270.5, 275., 0.],
            &[1, 1, 0],
            8,
            &[2., 4., 3., -1., f64::NAN, f64::NAN],
            2,
        )
        .unwrap();
        assert_eq!(seed, [-0.25, 0.375]);
    }
}
