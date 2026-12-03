//! Level and time-constant conversions shared by the DSP effects.

/// Level reported for silence by [`linear_to_db`]: the bottom of the meters.
pub const SILENCE_DB: f32 = -96.0;

/// Level reported by [`linear_to_db_detector`] for anything at or below
/// [`DETECTOR_SILENCE_LINEAR`]. Far below any threshold, so a silent
/// detector never triggers gain reduction.
pub const DETECTOR_SILENCE_DB: f32 = -300.0;

/// The linear level that is exactly [`DETECTOR_SILENCE_DB`].
pub const DETECTOR_SILENCE_LINEAR: f32 = 1e-15;

#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

/// dBFS of a linear gain or level; [`SILENCE_DB`] for zero or less.
#[inline]
pub fn linear_to_db(linear: f32) -> f32 {
    if linear <= 0.0 {
        SILENCE_DB
    } else {
        20.0 * linear.log10()
    }
}

/// dBFS of a detector envelope: continuous down to
/// [`DETECTOR_SILENCE_DB`], and that floor for anything quieter.
#[inline]
pub fn linear_to_db_detector(linear: f32) -> f32 {
    if linear <= DETECTOR_SILENCE_LINEAR {
        DETECTOR_SILENCE_DB
    } else {
        20.0 * linear.log10()
    }
}

/// One-pole smoothing coefficient for a time constant in milliseconds:
/// `exp(-1 / (τ · sr))`. τ is floored at 1 µs so a zero time cannot divide by
/// zero.
#[inline]
pub fn time_coeff(time_ms: f32, sample_rate: f32) -> f32 {
    let time_s = (time_ms * 0.001).max(1e-6);
    (-1.0 / (time_s * sample_rate)).exp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx::assert_abs_diff_eq;

    #[test]
    fn db_to_linear_round_trips() {
        assert_eq!(db_to_linear(0.0), 1.0);
        assert_abs_diff_eq!(db_to_linear(-6.0), 0.501_187, epsilon = 1e-6);
        assert_abs_diff_eq!(linear_to_db(db_to_linear(-37.5)), -37.5, epsilon = 1e-4);
    }

    /// Gate, de-esser and limiter: silence reads as −96 dB.
    #[test]
    fn linear_to_db_floors_silence_at_minus_96() {
        assert_eq!(linear_to_db(0.0), -96.0);
        assert_eq!(linear_to_db(-0.5), -96.0);
        assert_eq!(linear_to_db(1.0), 0.0);
        // No floor above zero: tiny levels go below −96.
        assert_abs_diff_eq!(linear_to_db(1e-6), -120.0, epsilon = 1e-3);
    }

    /// Compressor: the detector reads −300 dB at and below 1e-15.
    #[test]
    fn detector_floors_at_minus_300() {
        assert_eq!(linear_to_db_detector(0.0), -300.0);
        assert_eq!(linear_to_db_detector(1e-15), -300.0);
        assert_eq!(linear_to_db_detector(1e-20), -300.0);
        assert_abs_diff_eq!(linear_to_db_detector(1e-14), -280.0, epsilon = 1e-3);
        assert_eq!(linear_to_db_detector(1.0), 0.0);
    }

    #[test]
    fn time_coeff_is_one_pole_and_guards_zero() {
        assert_abs_diff_eq!(
            time_coeff(10.0, 48_000.0),
            (-1.0f32 / 480.0).exp(),
            epsilon = 1e-9
        );
        // τ below 1 µs (zero included) is treated as 1 µs instead of dividing by zero.
        let floor = (-1.0f32 / (1e-6 * 48_000.0)).exp();
        assert_eq!(time_coeff(0.0, 48_000.0), floor);
        assert_eq!(time_coeff(0.0001, 48_000.0), floor);
    }
}
