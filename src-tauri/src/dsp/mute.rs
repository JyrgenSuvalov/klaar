//! Smoothed global mute, applied to everything sent to the virtual mic.
//!
//! Kept separate from [`super::ProcessorChain`] because mute must hold even
//! when processing is bypassed and the chain does not run.
use std::sync::Arc;

use super::DspParams;

/// Time constant for the mute-on (un-→mute) ramp. ~2 ms gives instant
/// cough-suppression with no audible click.
pub const TAU_MUTE_ON: f32 = 0.002;

/// Time constant for the mute-off (mute-→un) ramp. ~10 ms gives a gentle,
/// pop-free re-entry.
pub const TAU_MUTE_OFF: f32 = 0.010;

/// Epsilon below which the smoothed gain snaps exactly to its target so the
/// settled state is bit-identical to a no-op multiply (×1.0) or hard mute
/// (×0.0).
///
/// The design doc cites `1e-6`, but f32 precision near 1.0 has a ULP of
/// ≈1.19e-7, and the per-sample increment of the one-pole stalls below that
/// ULP once the residual reaches ~3e-5. We use `1e-4` instead: still −80 dB
/// (well below audibility, and below the f32 noise floor of any realistic
/// downstream op), but comfortably above the f32 stall floor on the mute-off
/// ramp so the settled state is exact, not asymptotic. The tighter `1e-6`
/// would never trigger in practice — values would plateau at ~1−1.5e-5 on
/// mute-off and the stage would never settle on its exact target. See `snaps_to_exact_target` test.
const MUTE_SNAP_EPS: f32 = 1e-4;

/// One-pole coefficient for time constant `tau` (seconds) at `sample_rate` (Hz).
///
/// Derivation: a one-pole IIR with pole `a` reaches 63 % of step in `τ` when
/// `a = 1 - exp(-1/(τ·fs))`. The exp() is precomputed whenever the sample
/// rate changes, so the per-sample hot path is one branch + one mul + one add.
#[inline(always)]
fn mute_coeff(tau: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (tau * sample_rate)).exp()
}

/// Click-free gain ramp toward a target of 0.0 (silent) or 1.0 (pass),
/// with the mute stage's asymmetric time constants: fast toward silence,
/// gentle on the way back. Audio-thread private state; no atomics.
pub struct GainRamp {
    /// Current smoothed gain.
    current: f32,
    /// Sample rate the coefficients were last computed for.
    coeff_sr: f32,
    /// Cached one-pole coefficient for the 2 ms ramp toward silence.
    coeff_on: f32,
    /// Cached one-pole coefficient for the 10 ms ramp back to unity.
    coeff_off: f32,
}

impl GainRamp {
    /// A ramp settled at unity gain (a bit-exact no-op).
    pub fn new(sample_rate: f32) -> Self {
        Self {
            current: 1.0,
            coeff_sr: sample_rate,
            coeff_on: mute_coeff(TAU_MUTE_ON, sample_rate),
            coeff_off: mute_coeff(TAU_MUTE_OFF, sample_rate),
        }
    }

    /// Whether the gain has settled at exactly 0.0.
    #[inline]
    pub fn is_silent(&self) -> bool {
        self.current == 0.0
    }

    /// Ramp toward `target` across `buffer`, applying the gain in place.
    ///
    /// Real-time safety: no allocation, no lock, no log, no syscall. When
    /// settled at 1.0 the multiply is a no-op (×1.0), giving bit-identical
    /// output.
    #[inline]
    pub fn process(&mut self, buffer: &mut [f32], sample_rate: f32, target: f32) {
        if sample_rate != self.coeff_sr {
            self.coeff_sr = sample_rate;
            self.coeff_on = mute_coeff(TAU_MUTE_ON, sample_rate);
            self.coeff_off = mute_coeff(TAU_MUTE_OFF, sample_rate);
        }

        let mut current = self.current;
        for s in buffer.iter_mut() {
            // Asymmetric τ: toward silence (target < current) is the fast
            // 2 ms ramp; back toward unity is the gentler 10 ms ramp.
            let coeff = if target < current {
                self.coeff_on
            } else {
                self.coeff_off
            };
            current += coeff * (target - current);
            // Epsilon snap so the settled state is exact, avoiding asymptotic
            // residuals that would prevent a true bit-identical no-op.
            if (current - target).abs() < MUTE_SNAP_EPS {
                current = target;
            }
            *s *= current;
        }
        self.current = current;
    }
}

/// Click-free global mute. Owned exclusively by the output render callback;
/// reads the intent flag `DspParams::mute_target` and ramps toward it.
pub struct MuteStage {
    params: Arc<DspParams>,
    ramp: GainRamp,
}

impl MuteStage {
    pub fn new(params: Arc<DspParams>, sample_rate: f32) -> Self {
        Self {
            params,
            ramp: GainRamp::new(sample_rate),
        }
    }

    /// Apply the smoothed mute gain to every sample in `buffer` in place.
    /// Real-time safe.
    #[inline]
    pub fn process(&mut self, buffer: &mut [f32], sample_rate: f32) {
        // Snapshot the intent once per buffer: it changes at most a few
        // times per second, and this avoids hammering the cache line.
        let target = DspParams::get_f32(&self.params.mute_target);
        self.ramp.process(buffer, sample_rate, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn stage() -> MuteStage {
        MuteStage::new(Arc::new(DspParams::new()), SR)
    }

    /// Mute-on ramp settles to < 1 % of full level and is monotonically
    /// non-increasing. With τ=2 ms a one-pole takes ~10 ms (5 τ) to reach
    /// −40 dB; we measure at 12 ms so the < 0.01 assertion is comfortably
    /// satisfied without flake.
    #[test]
    fn mute_on_ramp_reaches_silence_and_is_monotonic() {
        let mut mute = stage();
        mute.params.set_muted(true);

        let n = (SR * 0.012) as usize; // 12 ms (~6 τ)
        let mut buf = vec![1.0_f32; n];
        mute.process(&mut buf, SR);

        assert!(
            buf[n - 1].abs() < 0.01,
            "expected output < 0.01 after the mute-on ramp, got {}",
            buf[n - 1]
        );
        for i in 1..n {
            assert!(
                buf[i].abs() <= buf[i - 1].abs() + 1e-7,
                "ramp not monotonic at i={i}: {} > {}",
                buf[i],
                buf[i - 1]
            );
        }
    }

    /// Mute-off ramp reaches near-unity (τ=10 ms gives >99 % settling well
    /// within 60 ms) and is monotonically non-decreasing.
    #[test]
    fn mute_off_ramp_reaches_unity_and_is_monotonic() {
        let mut mute = stage();
        // Start fully muted so the unmute ramps from 0 → 1.
        mute.ramp.current = 0.0;
        mute.params.set_muted(false);

        let n = (SR * 0.060) as usize; // 60 ms (~6 τ)
        let mut buf = vec![1.0_f32; n];
        mute.process(&mut buf, SR);

        assert!(
            buf[n - 1] > 0.99,
            "expected output > 0.99 after the mute-off ramp, got {}",
            buf[n - 1]
        );
        for i in 1..n {
            assert!(
                buf[i] >= buf[i - 1] - 1e-7,
                "ramp not monotonic at i={i}: {} < {}",
                buf[i],
                buf[i - 1]
            );
        }
    }

    /// The smoothed gain snaps to exact 0.0 / 1.0 once it crosses the
    /// epsilon settle threshold. No asymptotic residual.
    #[test]
    fn snaps_to_exact_target() {
        let mut mute = stage();

        mute.params.set_muted(true);
        let mut buf = vec![1.0_f32; (SR * 0.050) as usize];
        mute.process(&mut buf, SR);
        assert_eq!(
            mute.ramp.current, 0.0,
            "must snap to exact 0.0 after settling"
        );

        mute.params.set_muted(false);
        let mut buf = vec![1.0_f32; (SR * 0.200) as usize];
        mute.process(&mut buf, SR);
        assert_eq!(
            mute.ramp.current, 1.0,
            "must snap to exact 1.0 after settling"
        );
    }

    /// Settled unmuted, the stage is a bit-exact pass-through.
    #[test]
    fn settled_unmuted_is_no_op() {
        let mut mute = stage();
        assert_eq!(mute.ramp.current, 1.0);

        let mut buf: Vec<f32> = (0..256)
            .map(|i| (i as f32 / 256.0 * std::f32::consts::TAU).sin() * 0.7)
            .collect();
        let original = buf.clone();
        mute.process(&mut buf, SR);

        for (i, (a, b)) in original.iter().zip(buf.iter()).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "mute stage altered sample {i}: {a} → {b}"
            );
        }
    }

    #[test]
    fn coeffs_recompute_on_sample_rate_change() {
        let mut mute = stage();
        let initial_on = mute.ramp.coeff_on;
        let mut buf = vec![1.0_f32; 64];
        mute.process(&mut buf, 96_000.0);
        assert_ne!(
            mute.ramp.coeff_on, initial_on,
            "coefficients must follow the sample rate"
        );
        assert_eq!(mute.ramp.coeff_sr, 96_000.0);
    }
}
