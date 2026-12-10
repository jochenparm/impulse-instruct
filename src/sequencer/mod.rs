//! Rhythm helpers for the clock: cycle conditions, deterministic probability,
//! Euclidean patterns and swing.  Pure functions only.

pub mod render;
pub mod song;

/// Conditional-trigger gate — Monome-style "fire only every Nth voice
/// cycle".  `cond` is the 2-bit value stored on the step (0 = always,
/// 1 = every 2nd cycle, 2 = every 3rd, 3 = every 4th).  `voice_cycle`
/// is `step / voice_steps`, so the gate is independent for each
/// voice's natural cycle length and stays correct under polymeter.
#[inline]
pub fn cond_gate(voice_cycle: usize, cond: u8) -> bool {
    let n = (cond as usize + 1).max(1);
    voice_cycle.is_multiple_of(n)
}

/// Cheap deterministic probability gate — no allocation, no global state.
/// Returns true with probability `prob` (0.0–1.0).
/// Uses a Knuth-style hash of step + loop + voice_id as the random source.
#[inline]
pub fn prob_hit(prob: f32, step: usize, loop_count: u32, voice_id: u32) -> bool {
    if prob >= 1.0 {
        return true;
    }
    if prob <= 0.0 {
        return false;
    }
    // Combine all entropy sources into one 32-bit hash.
    let h = (step as u32)
        .wrapping_mul(2654435769)
        .wrapping_add(loop_count.wrapping_mul(1234567891))
        .wrapping_add(voice_id.wrapping_mul(0x9e3779b9));
    let norm = (h >> 8) as f32 / (u32::MAX >> 8) as f32; // 0..1
    norm < prob
}

// ─── Euclidean rhythm generator ───────────────────────────────────────────────

/// Distribute `pulses` evenly across `steps` using the Bjorklund algorithm.
/// Returns a `Vec<bool>` of length `steps` with `pulses` `true` values placed
/// as evenly as possible (Euclidean rhythm / Bjorklund distribution).
///
/// Classic examples: `(4, 16)` = 4-on-the-floor, `(5, 16)` = clave, `(3, 8)` = basic.
/// LLM trigger: "5-in-16 euclidean kick", "3-in-8 euclidean hi-hat".
pub fn euclidean_rhythm(pulses: usize, steps: usize) -> Vec<bool> {
    if steps == 0 {
        return vec![];
    }
    let pulses = pulses.min(steps);
    if pulses == 0 {
        return vec![false; steps];
    }
    if pulses == steps {
        return vec![true; steps];
    }

    // Bjorklund: build two groups iteratively.
    // pattern[i] = (ones, zeros) per group element.
    let mut pattern: Vec<(usize, usize)> = vec![(1, 0); pulses];
    let mut remainder: Vec<(usize, usize)> = vec![(0, 1); steps - pulses];

    while remainder.len() > 1 {
        let take = remainder.len().min(pattern.len());
        let next_pattern: Vec<(usize, usize)> = pattern
            .iter()
            .zip(remainder.iter())
            .map(|(a, b)| (a.0 + b.0, a.1 + b.1))
            .collect();
        let leftover: Vec<(usize, usize)> = if pattern.len() > take {
            pattern[take..].to_vec()
        } else {
            remainder[take..].to_vec()
        };
        pattern = next_pattern;
        remainder = leftover;
    }

    // Flatten groups into a bool vector.
    let mut result = Vec::with_capacity(steps);
    let flatten = |result: &mut Vec<bool>, groups: &[(usize, usize)]| {
        for (o, z) in groups {
            result.extend(std::iter::repeat_n(true, *o));
            result.extend(std::iter::repeat_n(false, *z));
        }
    };
    flatten(&mut result, &pattern);
    flatten(&mut result, &remainder);
    result.truncate(steps);
    result
}

/// Length of step `step` when the beat is swung: `swing` 0 keeps steps
/// equal; 0.5 puts the off-beat at 62.5 % of the pair, 1.0 at 75 % (a
/// triplet feel is 2/3).  Even steps (on the beat) grow, odd steps shrink by
/// the same amount, so each pair keeps its length.
pub fn swung_step_len(step_len: f64, step: usize, swing: f32) -> f64 {
    let offset = f64::from(swing.clamp(0.0, 1.0)) * 0.5;
    if step.is_multiple_of(2) {
        step_len * (1.0 + offset)
    } else {
        step_len * (1.0 - offset)
    }
}
