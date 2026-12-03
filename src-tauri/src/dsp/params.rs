/// Centralised atomic parameter storage for all DSP effects.
///
/// All fields are `AtomicU32` storing `f32` bits. This struct is `Arc`-shared
/// between the audio thread (reads) and IPC command handlers (writes).
///
/// Ranges and defaults live in [`super::param_table`].
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer, Serialize};

use super::param_table::{self as table, Param, EQ_BAND_COUNT, SCALAR_PARAMS};
use crate::profile_manager::{AllDspParams, EqBandData};

// ────────────────────────────────────────────────────────────────────────────
// Filter type enum
// ────────────────────────────────────────────────────────────────────────────

/// An EQ band's filter type, named in camelCase (`"highPass"`, `"lowShelf"`).
/// A profile naming a type this build doesn't know loads that band as a
/// bell; `set_eq_band` rejects an unknown name.
// Profiles read it through `deserialize_or_bell`; IPC reads it strictly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub enum FilterType {
    #[default]
    Bell = 0,
    HighPass = 1,
    LowPass = 2,
    HighShelf = 3,
    LowShelf = 4,
    /// RBJ BPF — passes a band around the centre, rejects low and high frequencies.
    /// Used internally by the de-esser sidechain. Skipped by serde (and so by
    /// the generated TypeScript type): no profile or IPC call can name it.
    #[serde(skip)]
    BandPass = 5,
    /// 48 dB/oct high-pass (8th-order Butterworth — 4 cascaded biquad stages).
    HighPass48 = 6,
    /// 48 dB/oct low-pass (8th-order Butterworth — 4 cascaded biquad stages).
    LowPass48 = 7,
}

impl FilterType {
    /// Inverse of `self as u8`; anything unknown reads as Bell.
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => FilterType::HighPass,
            2 => FilterType::LowPass,
            3 => FilterType::HighShelf,
            4 => FilterType::LowShelf,
            5 => FilterType::BandPass,
            6 => FilterType::HighPass48,
            7 => FilterType::LowPass48,
            _ => FilterType::Bell,
        }
    }

    /// This type, if an EQ band may use it (`BandPass` is internal).
    pub fn selectable(self) -> Option<Self> {
        Some(self).filter(|&t| t != FilterType::BandPass)
    }

    /// Deserialize a profile's filter type. A name this build doesn't know
    /// (hand-edited file, newer format) loads as `Bell` instead of failing
    /// the whole profile.
    pub fn deserialize_or_bell<'de, D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        let known: Result<Self, serde::de::value::Error> =
            FilterType::deserialize(name.as_str().into_deserializer());
        Ok(known.unwrap_or(FilterType::Bell))
    }

    /// Returns the number of cascaded biquad stages needed for this filter type.
    pub fn stage_count(self) -> usize {
        match self {
            FilterType::HighPass48 | FilterType::LowPass48 => 4,
            _ => 1,
        }
    }

    /// Returns the base filter type used for coefficient computation.
    /// HighPass48 uses HighPass coefficients per stage; LowPass48 uses LowPass.
    pub fn base_type(self) -> FilterType {
        match self {
            FilterType::HighPass48 => FilterType::HighPass,
            FilterType::LowPass48 => FilterType::LowPass,
            _ => self,
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// EQ band parameter group
// ────────────────────────────────────────────────────────────────────────────

pub struct EqBandParams {
    pub enabled: AtomicBool,
    pub filter_type: AtomicU8, // FilterType discriminant
    pub frequency: AtomicU32,  // Hz
    pub gain: AtomicU32,       // dB
    pub q: AtomicU32,          // Q factor
}

impl EqBandParams {
    fn new(band: &EqBandData) -> Self {
        let p = Self {
            enabled: AtomicBool::new(false),
            filter_type: AtomicU8::new(0),
            frequency: AtomicU32::new(0),
            gain: AtomicU32::new(0),
            q: AtomicU32::new(0),
        };
        p.store(
            band.enabled,
            band.filter_type,
            band.frequency,
            band.gain,
            band.q,
        );
        p
    }

    /// Write a whole band. Values are stored as given; callers validate or
    /// clamp them against `param_table` first.
    pub fn store(&self, enabled: bool, filter_type: FilterType, frequency: f32, gain: f32, q: f32) {
        self.set_enabled(enabled);
        self.set_filter_type(filter_type);
        self.frequency.store(frequency.to_bits(), Ordering::Relaxed);
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
        self.q.store(q.to_bits(), Ordering::Relaxed);
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_filter_type(&self, filter_type: FilterType) {
        self.filter_type.store(filter_type as u8, Ordering::Relaxed);
    }

    pub fn get_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn get_filter_type(&self) -> FilterType {
        FilterType::from_u8(self.filter_type.load(Ordering::Relaxed))
    }

    pub fn get_frequency(&self) -> f32 {
        f32::from_bits(self.frequency.load(Ordering::Relaxed))
    }

    pub fn get_gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    pub fn get_q(&self) -> f32 {
        f32::from_bits(self.q.load(Ordering::Relaxed))
    }
}

// ────────────────────────────────────────────────────────────────────────────
// DspParams
// ────────────────────────────────────────────────────────────────────────────

pub struct DspParams {
    // ── Per-effect bypass flags (written by UI, read by audio thread) ────────
    pub bypass_gate: AtomicBool,
    pub bypass_eq: AtomicBool,
    pub bypass_deesser: AtomicBool,
    pub bypass_compressor: AtomicBool,
    pub bypass_limiter: AtomicBool,

    // ── Noise Gate ──────────────────────────────────────────────────────────
    pub gate_threshold: AtomicU32,
    pub gate_attack: AtomicU32,
    pub gate_release: AtomicU32,
    pub gate_range: AtomicU32,

    // ── Parametric EQ (8 bands) ─────────────────────────────────────────────
    pub eq_bands: [EqBandParams; EQ_BAND_COUNT],

    // ── De-esser ────────────────────────────────────────────────────────────
    pub deesser_frequency: AtomicU32,
    pub deesser_threshold: AtomicU32,
    pub deesser_ratio: AtomicU32,
    pub deesser_attack_ms: AtomicU32,
    pub deesser_release_ms: AtomicU32,

    // ── Compressor ──────────────────────────────────────────────────────────
    pub comp_threshold: AtomicU32,
    pub comp_ratio: AtomicU32,
    pub comp_attack: AtomicU32,
    pub comp_release: AtomicU32,
    pub comp_makeup: AtomicU32,

    // ── Limiter ─────────────────────────────────────────────────────────────
    pub limiter_ceiling: AtomicU32,
    pub limiter_release: AtomicU32,

    // ── Global mute (post-limiter, smoothed in audio thread) ────────────────
    /// Mute intent flag, exposed to the audio thread. `1.0` = unmuted (pass),
    /// `0.0` = muted (silence). The audio thread one-pole-smooths a private
    /// gain toward this target with asymmetric τ; see `dsp::mute::MuteStage`.
    ///
    /// NOT persisted in profiles — `get_all_params` / `set_all_params` ignore
    /// it. Always initialises to `1.0` (unmuted) at process start.
    pub mute_target: AtomicU32,
}

impl DspParams {
    pub fn new() -> Self {
        fn init(p: Param) -> AtomicU32 {
            AtomicU32::new(p.default_value().to_bits())
        }
        Self {
            // Bypass flags: all effects active by default
            bypass_gate: AtomicBool::new(false),
            bypass_eq: AtomicBool::new(false),
            bypass_deesser: AtomicBool::new(false),
            bypass_compressor: AtomicBool::new(false),
            bypass_limiter: AtomicBool::new(false),

            gate_threshold: init(Param::GateThreshold),
            gate_attack: init(Param::GateAttack),
            gate_release: init(Param::GateRelease),
            gate_range: init(Param::GateRange),

            eq_bands: std::array::from_fn(|i| {
                EqBandParams::new(&EqBandData {
                    frequency: table::EQ_DEFAULT_FREQUENCIES[i],
                    ..EqBandData::default()
                })
            }),

            deesser_frequency: init(Param::DeEsserFrequency),
            deesser_threshold: init(Param::DeEsserThreshold),
            deesser_ratio: init(Param::DeEsserRatio),
            deesser_attack_ms: init(Param::DeEsserAttack),
            deesser_release_ms: init(Param::DeEsserRelease),

            comp_threshold: init(Param::CompThreshold),
            comp_ratio: init(Param::CompRatio),
            comp_attack: init(Param::CompAttack),
            comp_release: init(Param::CompRelease),
            comp_makeup: init(Param::CompMakeup),

            limiter_ceiling: init(Param::LimiterCeiling),
            limiter_release: init(Param::LimiterRelease),

            // Mute: 1.0 (unmuted). Always launches unmuted; never persisted.
            mute_target: AtomicU32::new(1.0f32.to_bits()),
        }
    }

    // ── Mute helpers ────────────────────────────────────────────────────────

    /// Read the current mute intent. `true` = muted.
    #[inline]
    pub fn is_muted(&self) -> bool {
        Self::get_f32(&self.mute_target) < 0.5
    }

    /// Set the mute intent. `true` = muted (target 0.0), `false` = unmuted (1.0).
    #[inline]
    pub fn set_muted(&self, muted: bool) {
        Self::set_f32(&self.mute_target, if muted { 0.0 } else { 1.0 });
    }

    /// Flip the mute intent and return the new boolean state (`true` = muted).
    #[inline]
    pub fn toggle_muted(&self) -> bool {
        let new_muted = !self.is_muted();
        self.set_muted(new_muted);
        new_muted
    }

    // ── Convenience helpers ─────────────────────────────────────────────────

    #[inline]
    pub fn get_f32(atomic: &AtomicU32) -> f32 {
        f32::from_bits(atomic.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_f32(atomic: &AtomicU32, value: f32) {
        atomic.store(value.to_bits(), Ordering::Relaxed);
    }

    /// The atomic holding a scalar parameter.
    pub fn scalar(&self, p: Param) -> &AtomicU32 {
        match p {
            Param::GateThreshold => &self.gate_threshold,
            Param::GateAttack => &self.gate_attack,
            Param::GateRelease => &self.gate_release,
            Param::GateRange => &self.gate_range,
            Param::DeEsserFrequency => &self.deesser_frequency,
            Param::DeEsserThreshold => &self.deesser_threshold,
            Param::DeEsserRatio => &self.deesser_ratio,
            Param::DeEsserAttack => &self.deesser_attack_ms,
            Param::DeEsserRelease => &self.deesser_release_ms,
            Param::CompThreshold => &self.comp_threshold,
            Param::CompRatio => &self.comp_ratio,
            Param::CompAttack => &self.comp_attack,
            Param::CompRelease => &self.comp_release,
            Param::CompMakeup => &self.comp_makeup,
            Param::LimiterCeiling => &self.limiter_ceiling,
            Param::LimiterRelease => &self.limiter_release,
        }
    }

    // Gate getters
    pub fn gate_threshold(&self) -> f32 {
        Self::get_f32(&self.gate_threshold)
    }
    pub fn gate_attack_ms(&self) -> f32 {
        Self::get_f32(&self.gate_attack)
    }
    pub fn gate_release_ms(&self) -> f32 {
        Self::get_f32(&self.gate_release)
    }
    pub fn gate_range_db(&self) -> f32 {
        Self::get_f32(&self.gate_range)
    }

    // De-esser getters
    pub fn deesser_frequency(&self) -> f32 {
        Self::get_f32(&self.deesser_frequency)
    }
    pub fn deesser_threshold(&self) -> f32 {
        Self::get_f32(&self.deesser_threshold)
    }
    pub fn deesser_ratio(&self) -> f32 {
        Self::get_f32(&self.deesser_ratio)
    }
    pub fn deesser_attack_ms(&self) -> f32 {
        Self::get_f32(&self.deesser_attack_ms)
    }
    pub fn deesser_release_ms(&self) -> f32 {
        Self::get_f32(&self.deesser_release_ms)
    }

    // Compressor getters
    pub fn comp_threshold(&self) -> f32 {
        Self::get_f32(&self.comp_threshold)
    }
    pub fn comp_ratio(&self) -> f32 {
        Self::get_f32(&self.comp_ratio)
    }
    pub fn comp_attack_ms(&self) -> f32 {
        Self::get_f32(&self.comp_attack)
    }
    pub fn comp_release_ms(&self) -> f32 {
        Self::get_f32(&self.comp_release)
    }
    pub fn comp_makeup_db(&self) -> f32 {
        Self::get_f32(&self.comp_makeup)
    }

    // Limiter getters
    pub fn limiter_ceiling_db(&self) -> f32 {
        Self::get_f32(&self.limiter_ceiling)
    }
    pub fn limiter_release_ms(&self) -> f32 {
        Self::get_f32(&self.limiter_release)
    }

    // ── Batch parameter read/write (for profile save/load) ─────────────────

    /// Snapshot all current atomic values into a serialisable struct.
    pub fn get_all_params(&self) -> AllDspParams {
        let mut all = AllDspParams::default();
        for d in &SCALAR_PARAMS {
            *all.scalar_mut(d.param) = Self::get_f32(self.scalar(d.param));
        }
        all.eq.bands = self
            .eq_bands
            .iter()
            .map(|b| EqBandData {
                enabled: b.get_enabled(),
                // Bands never hold an internal type; if one did, a profile
                // must still be able to store the band.
                filter_type: b.get_filter_type().selectable().unwrap_or_default(),
                frequency: b.get_frequency(),
                gain: b.get_gain(),
                q: b.get_q(),
            })
            .collect();
        all.noise_gate.bypassed = self.bypass_gate.load(Ordering::Relaxed);
        all.eq.bypassed = self.bypass_eq.load(Ordering::Relaxed);
        all.de_esser.bypassed = self.bypass_deesser.load(Ordering::Relaxed);
        all.compressor.bypassed = self.bypass_compressor.load(Ordering::Relaxed);
        all.limiter.bypassed = self.bypass_limiter.load(Ordering::Relaxed);
        all
    }

    /// Write all parameter values from a profile snapshot to the atomics.
    ///
    /// All values are clamped to their valid ranges before being written.  This
    /// guards against hand-edited profiles (or future schema changes) sending
    /// out-of-range values to the audio thread — e.g. a negative frequency or
    /// zero Q would produce NaN biquad coefficients.
    pub fn set_all_params(&self, params: &AllDspParams) {
        for d in &SCALAR_PARAMS {
            Self::set_f32(self.scalar(d.param), d.range.clamp(params.scalar(d.param)));
        }

        for (b, band) in self.eq_bands.iter().zip(&params.eq.bands) {
            b.store(
                band.enabled,
                band.filter_type.selectable().unwrap_or_default(),
                table::EQ_FREQUENCY.clamp(band.frequency),
                table::EQ_GAIN.clamp(band.gain),
                table::EQ_Q.clamp(band.q),
            );
        }

        self.bypass_gate
            .store(params.noise_gate.bypassed, Ordering::Relaxed);
        self.bypass_eq.store(params.eq.bypassed, Ordering::Relaxed);
        self.bypass_deesser
            .store(params.de_esser.bypassed, Ordering::Relaxed);
        self.bypass_compressor
            .store(params.compressor.bypassed, Ordering::Relaxed);
        self.bypass_limiter
            .store(params.limiter.bypassed, Ordering::Relaxed);
    }

    /// Load a profile's parameters and return what the engine now runs:
    /// the profile with every value clamped into range. The UI must show
    /// this, not the file's raw values, or a whole-band EQ update built from
    /// an out-of-range stored field would be rejected.
    pub fn apply_profile(&self, params: &AllDspParams) -> AllDspParams {
        self.set_all_params(params);
        self.get_all_params()
    }
}

impl Default for DspParams {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile_manager::*;

    #[test]
    fn get_all_params_returns_defaults() {
        let p = DspParams::new();
        let all = p.get_all_params();

        assert_eq!(all.noise_gate.threshold, -80.0);
        assert_eq!(all.noise_gate.attack, 10.0);
        assert!(!all.noise_gate.bypassed);
        assert_eq!(all.compressor.ratio, 1.0);
        assert_eq!(all.limiter.ceiling, 0.0);
        assert_eq!(all.eq.bands.len(), 8);
        assert_eq!(all.eq.bands[0].frequency, 80.0);
    }

    #[test]
    fn set_all_params_clamps_every_scalar_to_its_range() {
        let p = DspParams::new();
        let mut low = AllDspParams::default();
        let mut high = AllDspParams::default();
        for d in &SCALAR_PARAMS {
            *low.scalar_mut(d.param) = d.range.min - 1000.0;
            *high.scalar_mut(d.param) = d.range.max + 1000.0;
        }
        p.set_all_params(&low);
        for d in &SCALAR_PARAMS {
            assert_eq!(
                DspParams::get_f32(p.scalar(d.param)),
                d.range.min,
                "{:?}",
                d.param
            );
        }
        p.set_all_params(&high);
        for d in &SCALAR_PARAMS {
            assert_eq!(
                DspParams::get_f32(p.scalar(d.param)),
                d.range.max,
                "{:?}",
                d.param
            );
        }
    }

    #[test]
    fn set_all_params_clamps_eq_bands_and_maps_internal_types_to_bell() {
        let p = DspParams::new();
        let mut params = AllDspParams::default();
        params.eq.bands[2] = EqBandData {
            enabled: true,
            filter_type: FilterType::BandPass,
            frequency: -5.0,
            gain: 99.0,
            q: 0.0,
        };
        p.set_all_params(&params);
        let b = &p.eq_bands[2];
        assert_eq!(b.get_filter_type(), FilterType::Bell);
        assert_eq!(b.get_frequency(), 20.0);
        assert_eq!(b.get_gain(), 24.0);
        assert_eq!(b.get_q(), 0.1);
    }

    #[test]
    fn filter_type_round_trips_through_its_atomic() {
        use FilterType::*;
        let band = EqBandParams::new(&EqBandData::default());
        for ft in [
            Bell, HighPass, LowPass, HighShelf, LowShelf, BandPass, HighPass48, LowPass48,
        ] {
            band.set_filter_type(ft);
            assert_eq!(band.get_filter_type(), ft);
        }
        assert_eq!(FilterType::from_u8(200), Bell);
        band.set_enabled(false);
        assert!(!band.get_enabled());
    }

    #[test]
    fn engine_defaults_come_from_the_table() {
        let p = DspParams::new();
        for d in &SCALAR_PARAMS {
            assert_eq!(
                DspParams::get_f32(p.scalar(d.param)),
                d.range.default,
                "{:?}",
                d.param
            );
        }
        for (b, f) in p.eq_bands.iter().zip(table::EQ_DEFAULT_FREQUENCIES) {
            assert!(b.get_enabled());
            assert_eq!(b.get_filter_type(), FilterType::Bell);
            assert_eq!(b.get_frequency(), f);
            assert_eq!(b.get_gain(), 0.0);
            assert_eq!(b.get_q(), 1.0);
        }
    }

    #[test]
    fn set_all_params_updates_atomics() {
        let p = DspParams::new();
        let params = AllDspParams {
            noise_gate: NoiseGateParams {
                threshold: -30.0,
                attack: 5.0,
                release: 50.0,
                range: -40.0,
                bypassed: true,
            },
            compressor: CompressorParams {
                threshold: -20.0,
                ratio: 4.0,
                attack: 2.0,
                release: 200.0,
                makeup_gain: 6.0,
                bypassed: false,
            },
            limiter: LimiterParams {
                ceiling: -1.0,
                release: 50.0,
                bypassed: true,
            },
            ..Default::default()
        };

        p.set_all_params(&params);

        assert_eq!(p.gate_threshold(), -30.0);
        assert_eq!(p.gate_attack_ms(), 5.0);
        assert!(p.bypass_gate.load(Ordering::Relaxed));
        assert_eq!(p.comp_threshold(), -20.0);
        assert_eq!(p.comp_ratio(), 4.0);
        assert_eq!(p.comp_makeup_db(), 6.0);
        assert_eq!(p.limiter_ceiling_db(), -1.0);
        assert!(p.bypass_limiter.load(Ordering::Relaxed));
    }

    #[test]
    fn roundtrip_get_set_get() {
        let p = DspParams::new();
        let params = AllDspParams {
            noise_gate: NoiseGateParams {
                threshold: -25.0,
                attack: 3.0,
                release: 75.0,
                range: -50.0,
                bypassed: true,
            },
            eq: EqParams {
                bands: vec![
                    EqBandData {
                        enabled: false,
                        filter_type: FilterType::HighPass,
                        frequency: 100.0,
                        gain: 0.0,
                        q: 0.7,
                    },
                    EqBandData {
                        enabled: true,
                        filter_type: FilterType::Bell,
                        frequency: 250.0,
                        gain: 3.0,
                        q: 2.0,
                    },
                    EqBandData::default(),
                    EqBandData::default(),
                    EqBandData::default(),
                    EqBandData::default(),
                    EqBandData::default(),
                    EqBandData {
                        enabled: true,
                        filter_type: FilterType::LowPass,
                        frequency: 18000.0,
                        gain: 0.0,
                        q: 0.7,
                    },
                ],
                bypassed: true,
            },
            de_esser: DeEsserParams {
                frequency: 7000.0,
                threshold: -15.0,
                ratio: 6.0,
                attack_ms: 2.0,
                release_ms: 80.0,
                bypassed: false,
            },
            compressor: CompressorParams {
                threshold: -18.0,
                ratio: 3.0,
                attack: 5.0,
                release: 150.0,
                makeup_gain: 4.0,
                bypassed: false,
            },
            limiter: LimiterParams {
                ceiling: -0.5,
                release: 30.0,
                bypassed: false,
            },
        };

        p.set_all_params(&params);
        let readback = p.get_all_params();

        assert_eq!(readback.noise_gate, params.noise_gate);
        assert_eq!(readback.de_esser, params.de_esser);
        assert_eq!(readback.compressor, params.compressor);
        assert_eq!(readback.limiter, params.limiter);
        assert_eq!(readback.eq.bypassed, params.eq.bypassed);
        assert_eq!(readback.eq.bands.len(), 8);
        assert_eq!(readback.eq.bands[0].filter_type, FilterType::HighPass);
        assert!(!readback.eq.bands[0].enabled);
        assert_eq!(readback.eq.bands[1].gain, 3.0);
        assert_eq!(readback.eq.bands[7].filter_type, FilterType::LowPass);
    }
}
