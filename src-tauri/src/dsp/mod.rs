/// DSP module for Klaar.
///
/// Fixed processing chain: Noise Gate → Parametric EQ → De-esser → Compressor → Limiter
///
/// All processors are zero-allocation and lock-free on the audio thread.
/// Parameters are communicated via `Arc<DspParams>` (AtomicU32 / AtomicBool fields).
/// Bypass flags live in `DspParams` so the audio callback and command handlers
/// both access them without any mutex — pure atomic reads/writes.
pub mod biquad;
#[cfg(test)] pub mod chain_tests;
pub mod compressor;
pub mod deesser;
pub mod limiter;
pub mod mute;
pub mod noise_gate;
pub mod param_table;
pub mod params;
pub mod parametric_eq;
pub mod spectrum;
pub mod units;

pub use params::DspParams;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use compressor::Compressor;
use deesser::DeEsser;
use limiter::Limiter;
use noise_gate::NoiseGate;
use parametric_eq::ParametricEq;
use spectrum::SpectrumWriter;

// ────────────────────────────────────────────────────────────────────────────
// AudioProcessor trait
// ────────────────────────────────────────────────────────────────────────────

/// Common interface for all DSP effect processors.
///
/// Implementations MUST be:
/// - Zero-allocation (no heap alloc on the audio thread)
/// - Lock-free (no mutex, no channel send)
/// - Bounded in execution time
pub trait AudioProcessor: Send {
    /// Process `buffer` in-place at the given sample rate.
    fn process(&mut self, buffer: &mut [f32], sample_rate: f32);
    /// Reset all internal state (delay lines, envelope followers, etc.).
    /// Called when the audio engine restarts after a device change.
    #[allow(dead_code)]
    fn reset(&mut self);
}

// ────────────────────────────────────────────────────────────────────────────
// ProcessorChain
// ────────────────────────────────────────────────────────────────────────────

/// Fixed-order DSP processing chain.
///
/// Order: Noise Gate → Parametric EQ → De-esser → Compressor → Limiter
///
/// Bypass flags live in `Arc<DspParams>` — written by the UI thread via IPC,
/// read by the audio thread via `Ordering::Relaxed` loads. No locking.
pub struct ProcessorChain {
    params: Arc<DspParams>,
    pub noise_gate: NoiseGate,
    pub eq: ParametricEq,
    pub deesser: DeEsser,
    pub compressor: Compressor,
    pub limiter: Limiter,
    /// Spectrum analyzer writer — taps audio post-gate, pre-EQ.
    /// `None` until set via `set_spectrum_writer()`.
    spectrum_writer: Option<SpectrumWriter>,
}

impl ProcessorChain {
    pub fn new(params: Arc<DspParams>, sample_rate: f32) -> Self {
        Self {
            noise_gate: NoiseGate::new(params.clone(), sample_rate),
            eq: ParametricEq::new(params.clone(), sample_rate),
            deesser: DeEsser::new(params.clone(), sample_rate),
            compressor: Compressor::new(params.clone(), sample_rate),
            limiter: Limiter::new(params.clone(), sample_rate),
            spectrum_writer: None,
            params,
        }
    }

    /// Set the spectrum writer for post-gate, pre-EQ frequency analysis.
    pub fn set_spectrum_writer(&mut self, writer: SpectrumWriter) {
        self.spectrum_writer = Some(writer);
    }

    /// Process `buffer` through the full chain in fixed order.
    ///
    /// Bypass flags are read from `DspParams` atomics — no allocation, no locking.
    #[inline]
    pub fn process(&mut self, buffer: &mut [f32], sample_rate: f32) {
        let p = &self.params;

        if !p.bypass_gate.load(Ordering::Relaxed) {
            self.noise_gate.process(buffer, sample_rate);
        }

        // Spectrum tap: post-gate, pre-EQ — shows what the user is shaping
        if let Some(ref writer) = self.spectrum_writer {
            writer.push_samples(buffer);
        }

        if !p.bypass_eq.load(Ordering::Relaxed) {
            self.eq.process(buffer, sample_rate);
        }
        // De-esser runs unconditionally. The processor handles bypass
        // internally so the bandpass + envelope follower can keep the
        // sidechain meter live (and gain state hot) even when bypassed.
        self.deesser.process(buffer, sample_rate);
        if !p.bypass_compressor.load(Ordering::Relaxed) {
            self.compressor.process(buffer, sample_rate);
        }
        if !p.bypass_limiter.load(Ordering::Relaxed) {
            self.limiter.process(buffer, sample_rate);
        }
    }

    /// Reset all processors in the chain.
    /// Called when the audio engine restarts after a device change.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.noise_gate.reset();
        self.eq.reset();
        self.deesser.reset();
        self.compressor.reset();
        self.limiter.reset();
    }
}
