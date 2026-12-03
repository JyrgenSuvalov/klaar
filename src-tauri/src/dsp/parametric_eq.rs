use crate::dsp::biquad::{BiquadFilter, BUTTERWORTH_8TH_ORDER_QS, BUTTERWORTH_REF_Q};
use crate::dsp::params::DspParams;
/// 8-band Parametric EQ processor.
///
/// Each band has 4 pre-allocated BiquadFilter stages. For standard filters
/// (bell, HP, LP, shelves) only stage 0 is active. For 48 dB/oct filters
/// (HighPass48, LowPass48) all 4 stages run as a Butterworth cascade with
/// per-stage Q values scaled proportionally by the user's Q setting.
///
/// Parameters are read from Arc<DspParams> each buffer and passed to
/// BiquadFilter::update().
use std::sync::Arc;

pub struct ParametricEq {
    params: Arc<DspParams>,
    /// 8 bands × 4 stages per band. For single-stage filters, only [band][0] is used.
    bands: [[BiquadFilter; 4]; 8],
}

impl ParametricEq {
    pub fn new(params: Arc<DspParams>) -> Self {
        Self {
            params,
            bands: std::array::from_fn(|_| std::array::from_fn(|_| BiquadFilter::new())),
        }
    }

    /// Compute the per-stage Q values for 48 dB/oct Butterworth cascade.
    ///
    /// Stages 0–2 use fixed Butterworth Q values for clean slope rolloff.
    /// Stage 3 scales its Butterworth Q proportionally to the user's Q:
    ///   stage_3_q = BUTTERWORTH_Q[3] × (user_q / BUTTERWORTH_REF_Q)
    ///
    /// At user_q ≈ 0.707 (Butterworth reference), all 4 stages form a
    /// true 8th-order Butterworth — maximally flat passband, 48 dB/oct.
    /// Above 0.707, stage 3's Q increases, adding a resonant peak at cutoff.
    /// Below 0.707, the response becomes more overdamped (softer knee).
    #[inline]
    fn stage_qs(user_q: f32) -> [f32; 4] {
        let resonance_scale = user_q / BUTTERWORTH_REF_Q;
        [
            BUTTERWORTH_8TH_ORDER_QS[0],
            BUTTERWORTH_8TH_ORDER_QS[1],
            BUTTERWORTH_8TH_ORDER_QS[2],
            BUTTERWORTH_8TH_ORDER_QS[3] * resonance_scale,
        ]
    }
}

impl ParametricEq {
    /// Process `buffer` in place at `sample_rate`. Real-time safe: no
    /// allocation, no locks, bounded time.
    pub fn process(&mut self, buffer: &mut [f32], sample_rate: f32) {
        for (i, band_stages) in self.bands.iter_mut().enumerate() {
            let band = &self.params.eq_bands[i];

            if !band.get_enabled() {
                continue; // Skip disabled bands entirely
            }

            let filter_type = band.get_filter_type();
            let freq = band.get_frequency();
            let gain = band.get_gain();
            let q = band.get_q();
            let stage_count = filter_type.stage_count();
            let base_type = filter_type.base_type();

            if stage_count == 1 {
                // Single biquad stage (bell, HP, LP, shelves)
                band_stages[0].update(base_type, freq, gain, q, sample_rate);
                band_stages[0].process_buffer(buffer);
            } else {
                // 48 dB/oct: 3 fixed Butterworth stages + 1 user-Q resonance stage
                let qs = Self::stage_qs(q);
                for (stage_idx, stage_q) in qs.iter().enumerate() {
                    band_stages[stage_idx].update(base_type, freq, gain, *stage_q, sample_rate);
                    band_stages[stage_idx].process_buffer(buffer);
                }
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::biquad::Coeffs;
    use crate::dsp::params::{DspParams, FilterType};
    use std::sync::atomic::Ordering;

    const SR: f32 = 48000.0;

    fn sine_wave(freq: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * freq / SR * i as f32).sin())
            .collect()
    }

    fn rms(buf: &[f32]) -> f32 {
        let s: f32 = buf.iter().map(|x| x * x).sum();
        (s / buf.len() as f32).sqrt()
    }

    fn to_db(linear: f32) -> f32 {
        20.0 * linear.log10()
    }

    #[test]
    fn all_bands_flat_is_passthrough() {
        // Default params: all bands at 0 dB gain → passthrough
        let params = Arc::new(DspParams::new());
        let mut eq = ParametricEq::new(params);

        let sig = sine_wave(1000.0, 4096);
        let mut buf = sig.clone();
        eq.process(&mut buf, SR);

        // All zeros in, gain should be ~0 dB after settlement
        let in_rms = rms(&sig[512..]);
        let out_rms = rms(&buf[512..]);
        let gain_db = to_db(out_rms / in_rms);
        assert!(
            gain_db.abs() < 0.1,
            "Flat EQ should be transparent: got {gain_db:.3} dB"
        );
    }

    #[test]
    fn disabled_band_has_no_effect() {
        let params = Arc::new(DspParams::new());
        // Disable band 0, set it to +12 dB at 1 kHz
        params.eq_bands[0].set_enabled(false);
        params.eq_bands[0]
            .frequency
            .store(1000.0f32.to_bits(), Ordering::Relaxed);
        params.eq_bands[0]
            .gain
            .store(12.0f32.to_bits(), Ordering::Relaxed);
        params.eq_bands[0]
            .q
            .store(4.0f32.to_bits(), Ordering::Relaxed);

        let mut eq = ParametricEq::new(params);
        let sig = sine_wave(1000.0, 4096);
        let mut buf = sig.clone();
        eq.process(&mut buf, SR);

        let in_rms = rms(&sig[512..]);
        let out_rms = rms(&buf[512..]);
        let gain_db = to_db(out_rms / in_rms);
        assert!(
            gain_db.abs() < 0.1,
            "Disabled band must not affect signal: got {gain_db:.3} dB"
        );
    }

    #[test]
    fn enabled_band_boosts_at_centre_frequency() {
        let params = Arc::new(DspParams::new());
        // Disable all other bands, enable band 3 at +6 dB / 1 kHz / Q 4
        for band in &params.eq_bands {
            band.set_enabled(false);
        }
        params.eq_bands[3].set_enabled(true);
        params.eq_bands[3].set_filter_type(FilterType::Bell);
        params.eq_bands[3]
            .frequency
            .store(1000.0f32.to_bits(), Ordering::Relaxed);
        params.eq_bands[3]
            .gain
            .store(6.0f32.to_bits(), Ordering::Relaxed);
        params.eq_bands[3]
            .q
            .store(4.0f32.to_bits(), Ordering::Relaxed);

        let mut eq = ParametricEq::new(params);
        let sig = sine_wave(1000.0, 8192);
        let mut buf = sig.clone();
        eq.process(&mut buf, SR);

        let gain_db = to_db(rms(&buf[512..]) / rms(&sig[512..]));
        assert!(
            (gain_db - 6.0).abs() < 0.5,
            "Band +6 dB at 1 kHz: got {gain_db:.3} dB"
        );
    }

    #[test]
    fn multi_band_response_is_additive() {
        // Two bands both boosting the same 1 kHz signal: +3 dB + +3 dB ≈ +6 dB
        let params = Arc::new(DspParams::new());
        for band in &params.eq_bands {
            band.set_enabled(false);
        }
        for band in &params.eq_bands[..2] {
            band.set_enabled(true);
            band.set_filter_type(FilterType::Bell);
            band.frequency.store(1000.0f32.to_bits(), Ordering::Relaxed);
            band.gain.store(3.0f32.to_bits(), Ordering::Relaxed);
            band.q.store(4.0f32.to_bits(), Ordering::Relaxed);
        }

        let mut eq = ParametricEq::new(params);
        let sig = sine_wave(1000.0, 8192);
        let mut buf = sig.clone();
        eq.process(&mut buf, SR);

        let gain_db = to_db(rms(&buf[512..]) / rms(&sig[512..]));
        // Allow generous tolerance for combined phase/amplitude interaction
        assert!(
            (gain_db - 6.0).abs() < 1.5,
            "Two +3 dB bands should give ~+6 dB: got {gain_db:.3} dB"
        );
    }

    #[test]
    fn silence_in_silence_out() {
        let params = Arc::new(DspParams::new());
        let mut eq = ParametricEq::new(params);
        let mut buf = vec![0.0f32; 512];
        eq.process(&mut buf, SR);
        for s in &buf {
            assert!(s.abs() < 1e-12, "silence → silence, got {s}");
        }
    }

    // ── 48 dB/oct filter tests ──────────────────────────────────────────────

    #[test]
    fn highpass48_attenuates_more_steeply_than_highpass12() {
        // Compare HP12 vs HP48 at 1 kHz cutoff, measuring attenuation at 100 Hz.
        // HP12 = 12 dB/oct = ~20 dB at 1 decade below.
        // HP48 = 48 dB/oct = ~80 dB at 1 decade below.
        let params_12 = Arc::new(DspParams::new());
        let params_48 = Arc::new(DspParams::new());

        for p in [&params_12, &params_48] {
            for band in &p.eq_bands {
                band.set_enabled(false);
            }
            p.eq_bands[0].set_enabled(true);
            p.eq_bands[0]
                .frequency
                .store(1000.0f32.to_bits(), Ordering::Relaxed);
            p.eq_bands[0]
                .gain
                .store(0.0f32.to_bits(), Ordering::Relaxed);
            p.eq_bands[0].q.store(0.707f32.to_bits(), Ordering::Relaxed);
        }

        params_12.eq_bands[0].set_filter_type(FilterType::HighPass);
        params_48.eq_bands[0].set_filter_type(FilterType::HighPass48);

        let sig = sine_wave(100.0, 16384);

        let mut eq12 = ParametricEq::new(params_12);
        let mut buf12 = sig.clone();
        eq12.process(&mut buf12, SR);

        let mut eq48 = ParametricEq::new(params_48);
        let mut buf48 = sig.clone();
        eq48.process(&mut buf48, SR);

        let atten_12 = to_db(rms(&buf12[2048..]) / rms(&sig[2048..]));
        let atten_48 = to_db(rms(&buf48[2048..]) / rms(&sig[2048..]));

        // HP48 should attenuate significantly more than HP12
        assert!(
            atten_48 < atten_12 - 20.0,
            "HP48 should attenuate much more than HP12 at 100 Hz: HP12={atten_12:.1} dB, HP48={atten_48:.1} dB"
        );
    }

    #[test]
    fn lowpass48_attenuates_more_steeply_than_lowpass12() {
        let params_12 = Arc::new(DspParams::new());
        let params_48 = Arc::new(DspParams::new());

        for p in [&params_12, &params_48] {
            for band in &p.eq_bands {
                band.set_enabled(false);
            }
            p.eq_bands[0].set_enabled(true);
            p.eq_bands[0]
                .frequency
                .store(1000.0f32.to_bits(), Ordering::Relaxed);
            p.eq_bands[0]
                .gain
                .store(0.0f32.to_bits(), Ordering::Relaxed);
            p.eq_bands[0].q.store(0.707f32.to_bits(), Ordering::Relaxed);
        }

        params_12.eq_bands[0].set_filter_type(FilterType::LowPass);
        params_48.eq_bands[0].set_filter_type(FilterType::LowPass48);

        let sig = sine_wave(10000.0, 16384);

        let mut eq12 = ParametricEq::new(params_12);
        let mut buf12 = sig.clone();
        eq12.process(&mut buf12, SR);

        let mut eq48 = ParametricEq::new(params_48);
        let mut buf48 = sig.clone();
        eq48.process(&mut buf48, SR);

        let atten_12 = to_db(rms(&buf12[2048..]) / rms(&sig[2048..]));
        let atten_48 = to_db(rms(&buf48[2048..]) / rms(&sig[2048..]));

        assert!(
            atten_48 < atten_12 - 20.0,
            "LP48 should attenuate much more than LP12 at 10 kHz: LP12={atten_12:.1} dB, LP48={atten_48:.1} dB"
        );
    }

    #[test]
    fn highpass48_passes_above_cutoff() {
        let params = Arc::new(DspParams::new());
        for band in &params.eq_bands {
            band.set_enabled(false);
        }
        params.eq_bands[0].set_enabled(true);
        params.eq_bands[0].set_filter_type(FilterType::HighPass48);
        params.eq_bands[0]
            .frequency
            .store(200.0f32.to_bits(), Ordering::Relaxed);
        params.eq_bands[0]
            .q
            .store(0.707f32.to_bits(), Ordering::Relaxed);

        let mut eq = ParametricEq::new(params);
        let sig = sine_wave(8000.0, 8192);
        let mut buf = sig.clone();
        eq.process(&mut buf, SR);

        let gain_db = to_db(rms(&buf[1024..]) / rms(&sig[1024..]));
        assert!(
            gain_db > -1.0,
            "HP48 should pass 8 kHz near unity: got {gain_db:.2} dB"
        );
    }

    #[test]
    fn lowpass48_passes_below_cutoff() {
        let params = Arc::new(DspParams::new());
        for band in &params.eq_bands {
            band.set_enabled(false);
        }
        params.eq_bands[0].set_enabled(true);
        params.eq_bands[0].set_filter_type(FilterType::LowPass48);
        params.eq_bands[0]
            .frequency
            .store(8000.0f32.to_bits(), Ordering::Relaxed);
        params.eq_bands[0]
            .q
            .store(0.707f32.to_bits(), Ordering::Relaxed);

        let mut eq = ParametricEq::new(params);
        let sig = sine_wave(100.0, 8192);
        let mut buf = sig.clone();
        eq.process(&mut buf, SR);

        let gain_db = to_db(rms(&buf[1024..]) / rms(&sig[1024..]));
        assert!(
            gain_db > -1.0,
            "LP48 should pass 100 Hz near unity: got {gain_db:.2} dB"
        );
    }

    // ── Reference table shared with src/lib/eqMath.test.ts ────────────────
    //
    // The EQ display (`src/lib/eqMath.ts`) re-implements this maths in
    // TypeScript and is tested against the same numbers. A change here that
    // alters the response fails these tests; when it is intended, run
    //   cargo test --lib print_eq_reference_table -- --ignored --nocapture
    // paste its output into eqMath.test.ts, copy the same numbers into
    // `EQ_REFERENCES` below, and update eqMath.ts to match.

    /// Frequencies (Hz) at which `magnitudes_db` is measured.
    const EQ_REFERENCE_FREQS: [f64; 12] = [
        20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 12000.0, 16000.0, 20000.0,
    ];

    /// Bottom of the EQ display's dB axis; responses below it are drawn at
    /// the floor, and deep in the stop band they depend on f32 rounding.
    const EQ_DISPLAY_DB_MIN: f64 = -24.0;

    struct EqReference {
        name: &'static str,
        filter_type: FilterType,
        freq: f32,
        gain: f32,
        q: f32,
        sr: f32,
        /// `Coeffs::compute` as [b0, b1, b2, a1, a2] (a0 normalised to 1).
        /// For the 48 dB/oct types: the base HP/LP section at the band's Q.
        coeffs: [f32; 5],
        /// Response of a `ParametricEq` with only band 0 enabled.
        magnitudes_db: [f64; 12],
    }

    const EQ_REFERENCES: &[EqReference] = &[
        EqReference {
            name: "bell",
            filter_type: FilterType::Bell,
            freq: 1000.0,
            gain: 6.0,
            q: 1.0,
            sr: 48000.0,
            coeffs: [
                1.0439531e0,
                -1.8953207e0,
                8.677223e-1,
                -1.8953207e0,
                9.1167533e-1,
            ],
            magnitudes_db: [
                0.0026, 0.0162, 0.0652, 0.2665, 1.8794, 6.0000, 1.8660, 0.4053, 0.0844, 0.0280,
                0.0093, 0.0020,
            ],
        },
        EqReference {
            name: "bell",
            filter_type: FilterType::Bell,
            freq: 200.0,
            gain: -12.0,
            q: 4.0,
            sr: 44100.0,
            coeffs: [
                9.947165e-1,
                -1.9850821e0,
                9.9117184e-1,
                -1.9850821e0,
                9.8588836e-1,
            ],
            magnitudes_db: [
                -0.0106, -0.0717, -0.4257, -11.9999, -0.2227, -0.0435, -0.0102, -0.0024, -0.0005,
                -0.0002, -0.0000, -0.0000,
            ],
        },
        EqReference {
            name: "highShelf",
            filter_type: FilterType::HighShelf,
            freq: 4000.0,
            gain: 6.0,
            q: 1.0,
            sr: 48000.0,
            coeffs: [
                1.7934779e0,
                -2.6676269e0,
                1.1598523e0,
                -1.2657242e0,
                5.514274e-1,
            ],
            magnitudes_db: [
                -0.0001, -0.0005, -0.0018, -0.0073, -0.0449, -0.1699, -0.4418, 3.0000, 6.4320,
                6.2002, 6.0713, 6.0157,
            ],
        },
        EqReference {
            name: "highShelf",
            filter_type: FilterType::HighShelf,
            freq: 8000.0,
            gain: -9.0,
            q: 2.5,
            sr: 48000.0,
            coeffs: [
                4.7903895e-1,
                -2.2699054e-1,
                3.2481173e-1,
                -1.1642225e0,
                7.4108267e-1,
            ],
            magnitudes_db: [
                0.0000, 0.0003, 0.0011, 0.0045, 0.0279, 0.1128, 0.4707, 2.2447, -4.5000, -12.7618,
                -10.0593, -9.2115,
            ],
        },
        EqReference {
            name: "highShelf",
            filter_type: FilterType::HighShelf,
            freq: 10000.0,
            gain: 24.0,
            q: 18.0,
            sr: 96000.0,
            coeffs: [
                1.0998309e1,
                -2.0570133e1,
                1.0798092e1,
                -7.234396e-1,
                9.4970775e-1,
            ],
            magnitudes_db: [
                -0.0001, -0.0007, -0.0030, -0.0120, -0.0755, -0.3069, -1.3112, -7.5496, 4.8989,
                17.9121, 31.5754, 36.4706,
            ],
        },
        EqReference {
            name: "lowShelf",
            filter_type: FilterType::LowShelf,
            freq: 120.0,
            gain: 6.0,
            q: 0.707,
            sr: 48000.0,
            coeffs: [
                1.0038633e0,
                -1.9812205e0,
                9.7770256e-1,
                -1.9813067e0,
                9.814796e-1,
            ],
            magnitudes_db: [
                6.0036, 5.8179, 4.0132, 0.7242, 0.0211, 0.0013, 0.0001, 0.0000, -0.0000, -0.0000,
                0.0000, 0.0000,
            ],
        },
        EqReference {
            name: "lowShelf",
            filter_type: FilterType::LowShelf,
            freq: 300.0,
            gain: -12.0,
            q: 3.0,
            sr: 44100.0,
            coeffs: [
                9.9435914e-1,
                -1.9778339e0,
                9.843806e-1,
                -1.9764835e0,
                9.800902e-1,
            ],
            magnitudes_db: [
                -12.0553, -12.3510, -13.5365, -19.5193, 6.3771, 1.2112, 0.2785, 0.0656, 0.0137,
                0.0042, 0.0012, 0.0001,
            ],
        },
        EqReference {
            name: "highPass",
            filter_type: FilterType::HighPass,
            freq: 80.0,
            gain: 0.0,
            q: 0.707,
            sr: 48000.0,
            coeffs: [
                9.926215e-1,
                -1.985243e0,
                9.926215e-1,
                -1.9851885e0,
                9.852973e-1,
            ],
            magnitudes_db: [
                -24.1446, -8.7893, -1.4941, -0.1107, -0.0030, -0.0002, -0.0000, -0.0000, -0.0000,
                0.0000, 0.0000, 0.0000,
            ],
        },
        EqReference {
            name: "lowPass",
            filter_type: FilterType::LowPass,
            freq: 12000.0,
            gain: 0.0,
            q: 2.0,
            sr: 44100.0,
            coeffs: [
                4.562661e-1,
                9.125322e-1,
                4.562661e-1,
                2.2197595e-1,
                6.0308856e-1,
            ],
            magnitudes_db: [
                0.0000, 0.0001, 0.0003, 0.0012, 0.0073, 0.0293, 0.1189, 0.5032, 2.5749, 6.0206,
                -8.7775, -30.6571,
            ],
        },
        EqReference {
            name: "highPass48",
            filter_type: FilterType::HighPass48,
            freq: 100.0,
            gain: 0.0,
            q: 0.707,
            sr: 48000.0,
            coeffs: [
                9.907853e-1,
                -1.9815706e0,
                9.907853e-1,
                -1.9814857e0,
                9.816555e-1,
            ],
            magnitudes_db: [
                -74.7530, -48.4371, -3.0145, -0.0020, -0.0004, -0.0001, -0.0000, -0.0000, -0.0000,
                0.0000, 0.0000, 0.0000,
            ],
        },
        EqReference {
            name: "lowPass48",
            filter_type: FilterType::LowPass48,
            freq: 10000.0,
            gain: 0.0,
            q: 1.5,
            sr: 48000.0,
            coeffs: [
                2.803309e-1,
                5.606618e-1,
                2.803309e-1,
                -3.91564e-1,
                5.128876e-1,
            ],
            magnitudes_db: [
                -0.0000, 0.0000, 0.0000, 0.0001, 0.0009, 0.0038, 0.0160, 0.0799, 1.1696, -17.1030,
                -56.4212, -109.8430,
            ],
        },
    ];

    /// Magnitude response (dB) of a `ParametricEq` with only band 0 enabled,
    /// at each of `EQ_REFERENCE_FREQS`: the DFT of its impulse response.
    fn measured_response_db(r: &EqReference) -> [f64; 12] {
        let params = Arc::new(DspParams::new());
        for band in &params.eq_bands {
            band.set_enabled(false);
        }
        let b = &params.eq_bands[0];
        b.set_enabled(true);
        b.set_filter_type(r.filter_type);
        b.frequency.store(r.freq.to_bits(), Ordering::Relaxed);
        b.gain.store(r.gain.to_bits(), Ordering::Relaxed);
        b.q.store(r.q.to_bits(), Ordering::Relaxed);

        let mut eq = ParametricEq::new(params);
        let mut ir = vec![0.0f32; 1 << 17];
        ir[0] = 1.0;
        eq.process(&mut ir, r.sr);

        EQ_REFERENCE_FREQS.map(|f| {
            let w = 2.0 * std::f64::consts::PI * f / r.sr as f64;
            let (re, im) = ir
                .iter()
                .enumerate()
                .fold((0.0f64, 0.0f64), |(re, im), (k, x)| {
                    let phase = w * k as f64;
                    (re + *x as f64 * phase.cos(), im - *x as f64 * phase.sin())
                });
            20.0 * re.hypot(im).log10()
        })
    }

    fn reference_label(r: &EqReference) -> String {
        format!("{} {} Hz {} dB Q{} @ {}", r.name, r.freq, r.gain, r.q, r.sr)
    }

    #[test]
    fn coefficients_match_eq_display_reference() {
        for r in EQ_REFERENCES {
            let c = Coeffs::compute(r.filter_type, r.freq, r.gain, r.q, r.sr);
            let actual = [c.b0, c.b1, c.b2, c.a1, c.a2];
            for (i, (a, e)) in actual.iter().zip(r.coeffs.iter()).enumerate() {
                let tolerance = 1e-5 * e.abs().max(1.0);
                assert!(
                    (a - e).abs() <= tolerance,
                    "{}: coeff {i} is {a:e}, reference {e:e}",
                    reference_label(r)
                );
            }
        }
    }

    #[test]
    fn response_matches_eq_display_reference() {
        for r in EQ_REFERENCES {
            let measured = measured_response_db(r);
            for ((f, m), e) in EQ_REFERENCE_FREQS.iter().zip(measured).zip(r.magnitudes_db) {
                if e >= EQ_DISPLAY_DB_MIN {
                    assert!(
                        (m - e).abs() <= 0.005,
                        "{}: {f} Hz is {m:.4} dB, reference {e:.4} dB",
                        reference_label(r)
                    );
                } else {
                    assert!(
                        m < EQ_DISPLAY_DB_MIN,
                        "{}: {f} Hz is {m:.4} dB, reference {e:.4} dB",
                        reference_label(r)
                    );
                }
            }
        }
    }

    /// Prints the reference table in the TypeScript form used by
    /// `src/lib/eqMath.test.ts`, for regenerating both tables.
    #[test]
    #[ignore]
    fn print_eq_reference_table() {
        for r in EQ_REFERENCES {
            let c = Coeffs::compute(r.filter_type, r.freq, r.gain, r.q, r.sr);
            let mags: Vec<String> = measured_response_db(r)
                .iter()
                .map(|m| format!("{m:.4}"))
                .collect();
            println!(
                "  {{ filterType: \"{}\", frequency: {}, gain: {}, q: {}, sampleRate: {}, coeffs: [{:e}, {:e}, {:e}, {:e}, {:e}], magnitudesDb: [{}] }},",
                r.name, r.freq, r.gain, r.q, r.sr, c.b0, c.b1, c.b2, c.a1, c.a2, mags.join(", ")
            );
        }
    }
}
