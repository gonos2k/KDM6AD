//! Proposal arithmetic for the native fixed-slot T/Q loop.

/// Field-major buffers in (theta, qv) × column × level order.
/// `active` already accounts for held columns and the selected sky regime.
pub struct ProposalInput<'a> {
    pub levels: usize,
    pub gradient: &'a [f64],
    pub initial_vapor: &'a [f64],
    pub cumulative: &'a [f64],
    pub active: &'a [u8],
    pub step_scale: f64,
    pub dt: f64,
}

/// Construct the saved tendency rates for one fixed-slot proposal. The host
/// uses these rates times dt as its cumulative initialization increment.
pub fn proposal_rates(input: ProposalInput<'_>) -> Result<Vec<f64>, &'static str> {
    let count = input
        .active
        .len()
        .checked_mul(input.levels)
        .filter(|&n| n != 0)
        .ok_or("invalid proposal dimensions")?;
    let joint = count.checked_mul(2).ok_or("proposal is too large")?;
    if input.initial_vapor.len() != count
        || input.gradient.len() != joint
        || input.cumulative.len() != joint
        || input.active.iter().any(|&flag| flag > 1)
        || input
            .initial_vapor
            .iter()
            .any(|v| !v.is_finite() || *v < 0.)
        || input
            .gradient
            .iter()
            .chain(input.cumulative)
            .any(|v| !v.is_finite())
        || !input.step_scale.is_finite()
        || input.step_scale <= 0.
        || !input.dt.is_finite()
        || input.dt <= 0.
    {
        return Err("invalid native proposal arguments");
    }
    let mut result = vec![0.; joint];
    for (column, &active) in input.active.iter().enumerate() {
        let begin = column * input.levels;
        let end = begin + input.levels;
        let scales = |k: usize| [0.25, 0.02 * input.initial_vapor[k]];
        let mut norm = 0_f64;
        for k in begin..end {
            let s = scales(k);
            norm = norm.max((input.gradient[k] * s[0]).abs());
            norm = norm.max((input.gradient[count + k] * s[1]).abs());
        }
        for k in begin..end {
            let s = scales(k);
            for (field, scale) in s.into_iter().enumerate() {
                let i = field * count + k;
                let departure = if active != 0 && norm > 0. {
                    -(input.gradient[i] * scale) / norm * scale
                } else {
                    0.
                };
                let value = input.cumulative[i] + input.step_scale * departure;
                let value = if field == 1 {
                    value.max(-0.95 * input.initial_vapor[k])
                } else {
                    value
                };
                result[i] = value / input.dt;
            }
        }
    }
    if result.iter().any(|rate| !rate.is_finite()) {
        return Err("nonfinite proposal rates");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{proposal_rates, ProposalInput};

    #[test]
    fn normalizes_over_both_fields_honors_held_columns_and_clips_vapor() {
        let output = proposal_rates(ProposalInput {
            levels: 1,
            gradient: &[1., 1., 0.5, 20.],
            initial_vapor: &[0.01, 0.02],
            cumulative: &[0.1, 0.2, -1., 0.01],
            active: &[1, 0],
            step_scale: 0.4,
            dt: 20.,
        })
        .unwrap();
        assert_eq!(output, [0., 0.01, (-0.95 * 0.01) / 20., 0.0005]);
    }
}
