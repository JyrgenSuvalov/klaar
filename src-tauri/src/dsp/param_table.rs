//! The one definition of every user-facing DSP parameter: its IPC name,
//! valid range, default, reset value and display unit.
//!
//! Everything else derives from this table: `set_param` validation,
//! `set_eq_band` validation, the clamping applied to loaded profiles,
//! `DspParams::new`, the profile structs' `Default`s (which also fill fields
//! missing from a profile file), and — through the checked-in
//! `src/generated/dsp-params.json` — the frontend's defaults, knob ranges and
//! double-click reset values.
//!
//! `default` is the engine's cold-start state: every effect is transparent
//! except the de-esser, whose −20 dB threshold is audible on first use.
//! `reset` is the starter profile's value (a usable voice chain), which a
//! knob returns to on double-click; resetting to the transparent default
//! would switch the effect off instead.

use serde::Serialize;

/// Range, default, reset value and display unit of one parameter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ParamRange {
    pub min: f32,
    pub max: f32,
    /// Engine cold-start value.
    pub default: f32,
    /// Starter-profile value; double-click reset target.
    pub reset: f32,
    /// Display unit shown next to the value in the UI (may be empty).
    pub unit: &'static str,
}

impl ParamRange {
    const fn new(min: f32, max: f32, default: f32, reset: f32, unit: &'static str) -> Self {
        Self {
            min,
            max,
            default,
            reset,
            unit,
        }
    }

    /// Whether `v` is inside the range. NaN never is.
    pub fn contains(&self, v: f32) -> bool {
        (self.min..=self.max).contains(&v)
    }

    /// `v` forced into the range; NaN becomes the default.
    pub fn clamp(&self, v: f32) -> f32 {
        if v.is_nan() {
            self.default
        } else {
            v.clamp(self.min, self.max)
        }
    }

    /// `Ok(v)` when in range, otherwise an error naming `what`.
    pub fn validate(&self, what: &str, v: f32) -> Result<f32, String> {
        if self.contains(v) {
            Ok(v)
        } else {
            Err(format!(
                "{what} value {v} out of range (expected {}..={})",
                self.min, self.max
            ))
        }
    }
}

/// IPC effect names (camelCase, matching the frontend's `DspState` keys).
pub const NOISE_GATE: &str = "noiseGate";
pub const DE_ESSER: &str = "deEsser";
pub const COMPRESSOR: &str = "compressor";
pub const LIMITER: &str = "limiter";

/// Every scalar (non-EQ) parameter. The discriminant indexes [`SCALAR_PARAMS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Param {
    GateThreshold,
    GateAttack,
    GateRelease,
    GateRange,
    DeEsserFrequency,
    DeEsserThreshold,
    DeEsserRatio,
    DeEsserAttack,
    DeEsserRelease,
    CompThreshold,
    CompRatio,
    CompAttack,
    CompRelease,
    CompMakeup,
    LimiterCeiling,
    LimiterRelease,
}

/// One row of the table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamDef {
    pub param: Param,
    /// IPC effect name, e.g. `"noiseGate"`.
    pub effect: &'static str,
    /// IPC parameter name within the effect, e.g. `"makeupGain"`.
    pub key: &'static str,
    pub range: ParamRange,
}

const fn def(param: Param, effect: &'static str, key: &'static str, range: ParamRange) -> ParamDef {
    ParamDef {
        param,
        effect,
        key,
        range,
    }
}

/// The scalar parameter table, in [`Param`] discriminant order.
pub const SCALAR_PARAMS: [ParamDef; 16] = [
    //                                                     min      max     default  reset
    def(
        Param::GateThreshold,
        NOISE_GATE,
        "threshold",
        ParamRange::new(-80.0, 0.0, -80.0, -40.0, "dB"),
    ),
    def(
        Param::GateAttack,
        NOISE_GATE,
        "attack",
        ParamRange::new(0.1, 100.0, 10.0, 5.0, "ms"),
    ),
    def(
        Param::GateRelease,
        NOISE_GATE,
        "release",
        ParamRange::new(1.0, 1000.0, 100.0, 50.0, "ms"),
    ),
    def(
        Param::GateRange,
        NOISE_GATE,
        "range",
        ParamRange::new(-80.0, 0.0, -60.0, -60.0, "dB"),
    ),
    def(
        Param::DeEsserFrequency,
        DE_ESSER,
        "frequency",
        ParamRange::new(2000.0, 12000.0, 6000.0, 6000.0, "Hz"),
    ),
    def(
        Param::DeEsserThreshold,
        DE_ESSER,
        "threshold",
        ParamRange::new(-40.0, 0.0, -20.0, -20.0, "dB"),
    ),
    def(
        Param::DeEsserRatio,
        DE_ESSER,
        "ratio",
        ParamRange::new(1.0, 10.0, 4.0, 4.0, ":1"),
    ),
    def(
        Param::DeEsserAttack,
        DE_ESSER,
        "attack",
        ParamRange::new(0.1, 10.0, 1.0, 1.0, "ms"),
    ),
    def(
        Param::DeEsserRelease,
        DE_ESSER,
        "release",
        ParamRange::new(10.0, 500.0, 50.0, 50.0, "ms"),
    ),
    def(
        Param::CompThreshold,
        COMPRESSOR,
        "threshold",
        ParamRange::new(-60.0, 0.0, 0.0, -18.0, "dB"),
    ),
    def(
        Param::CompRatio,
        COMPRESSOR,
        "ratio",
        ParamRange::new(1.0, 20.0, 1.0, 3.0, ":1"),
    ),
    def(
        Param::CompAttack,
        COMPRESSOR,
        "attack",
        ParamRange::new(0.1, 100.0, 10.0, 10.0, "ms"),
    ),
    def(
        Param::CompRelease,
        COMPRESSOR,
        "release",
        ParamRange::new(1.0, 1000.0, 100.0, 100.0, "ms"),
    ),
    def(
        Param::CompMakeup,
        COMPRESSOR,
        "makeupGain",
        ParamRange::new(0.0, 30.0, 0.0, 0.0, "dB"),
    ),
    def(
        Param::LimiterCeiling,
        LIMITER,
        "ceiling",
        ParamRange::new(-20.0, 0.0, 0.0, -1.0, "dBFS"),
    ),
    def(
        Param::LimiterRelease,
        LIMITER,
        "release",
        ParamRange::new(1.0, 500.0, 100.0, 50.0, "ms"),
    ),
];

impl Param {
    pub fn def(self) -> &'static ParamDef {
        &SCALAR_PARAMS[self as usize]
    }

    pub fn range(self) -> &'static ParamRange {
        &self.def().range
    }

    pub fn default_value(self) -> f32 {
        self.range().default
    }

    /// Look a parameter up by its IPC effect and parameter names.
    pub fn find(effect: &str, key: &str) -> Option<Param> {
        SCALAR_PARAMS
            .iter()
            .find(|d| d.effect == effect && d.key == key)
            .map(|d| d.param)
    }
}

// ── Parametric EQ ───────────────────────────────────────────────────────────

pub const EQ_BAND_COUNT: usize = 8;

/// Per-band ranges. The defaults are those of a generic band (used for a band
/// missing from a profile file); each band's own home frequency is in
/// [`EQ_DEFAULT_FREQUENCIES`]. The starter profile's EQ is the default flat
/// EQ, so a band knob resets to its default (frequency: the band's home).
pub const EQ_FREQUENCY: ParamRange = ParamRange::new(20.0, 20000.0, 1000.0, 1000.0, "Hz");
pub const EQ_GAIN: ParamRange = ParamRange::new(-24.0, 24.0, 0.0, 0.0, "dB");
pub const EQ_Q: ParamRange = ParamRange::new(0.1, 18.0, 1.0, 1.0, "");

/// Default centre frequency of each band. All bands default to an enabled
/// bell at 0 dB gain, so the EQ starts flat.
pub const EQ_DEFAULT_FREQUENCIES: [f32; EQ_BAND_COUNT] =
    [80.0, 200.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0, 16000.0];

#[cfg(test)]
mod tests {
    use super::*;

    // ── JSON export for the frontend ────────────────────────────────────────

    /// The table as the frontend reads it from `src/generated/dsp-params.json`.
    ///
    /// Serialised directly (not through `serde_json::Value`) so `f32`s keep their
    /// shortest form: `0.1`, not `0.10000000149011612`.
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct FrontendTable {
        effects: Effects,
        eq_band: EqBandRanges,
        eq_default_bands: Vec<crate::profile_manager::EqBandData>,
    }

    /// `{ effect: { key: range } }`, in table order.
    struct Effects;

    impl Serialize for Effects {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            struct Keys(&'static str);
            impl Serialize for Keys {
                fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                    s.collect_map(
                        SCALAR_PARAMS
                            .iter()
                            .filter(|d| d.effect == self.0)
                            .map(|d| (d.key, d.range)),
                    )
                }
            }
            let mut effects: Vec<&'static str> = Vec::new();
            for d in &SCALAR_PARAMS {
                if !effects.contains(&d.effect) {
                    effects.push(d.effect);
                }
            }
            s.collect_map(effects.into_iter().map(|e| (e, Keys(e))))
        }
    }

    #[derive(Serialize)]
    struct EqBandRanges {
        frequency: ParamRange,
        gain: ParamRange,
        q: ParamRange,
    }

    fn frontend_table() -> FrontendTable {
        FrontendTable {
            effects: Effects,
            eq_band: EqBandRanges {
                frequency: EQ_FREQUENCY,
                gain: EQ_GAIN,
                q: EQ_Q,
            },
            eq_default_bands: crate::profile_manager::EqParams::default().bands,
        }
    }

    #[test]
    fn table_is_in_discriminant_order() {
        for (i, d) in SCALAR_PARAMS.iter().enumerate() {
            assert_eq!(d.param as usize, i, "{:?} is out of place", d.param);
        }
    }

    #[test]
    fn ipc_names_are_unique() {
        for (i, a) in SCALAR_PARAMS.iter().enumerate() {
            for b in &SCALAR_PARAMS[i + 1..] {
                assert!(
                    (a.effect, a.key) != (b.effect, b.key),
                    "{}.{} appears twice",
                    a.effect,
                    a.key
                );
            }
        }
    }

    #[test]
    fn every_default_is_inside_its_range() {
        let eq = [EQ_FREQUENCY, EQ_GAIN, EQ_Q];
        for r in SCALAR_PARAMS.iter().map(|d| &d.range).chain(eq.iter()) {
            assert!(r.min < r.max, "{r:?}");
            assert!(r.contains(r.default), "{r:?}");
            assert!(r.contains(r.reset), "{r:?}");
        }
        for f in EQ_DEFAULT_FREQUENCIES {
            assert!(EQ_FREQUENCY.contains(f), "{f}");
        }
    }

    #[test]
    fn find_uses_camel_case_ipc_names() {
        assert_eq!(
            Param::find(COMPRESSOR, "makeupGain"),
            Some(Param::CompMakeup)
        );
        assert_eq!(Param::find(COMPRESSOR, "makeup_gain"), None);
        assert_eq!(Param::find(DE_ESSER, "attack"), Some(Param::DeEsserAttack));
        assert_eq!(Param::find("eq", "gain"), None);
    }

    #[test]
    fn validation_rejects_out_of_range_and_nan() {
        let r = Param::GateRange.range();
        assert_eq!(r.validate("noiseGate.range", -80.0), Ok(-80.0));
        assert_eq!(r.validate("noiseGate.range", 0.0), Ok(0.0));
        assert!(r.validate("noiseGate.range", 0.5).is_err());
        assert!(r.validate("noiseGate.range", f32::NAN).is_err());
        assert!(r.validate("noiseGate.range", f32::NEG_INFINITY).is_err());
    }

    #[test]
    fn clamp_bounds_values_and_replaces_nan_with_the_default() {
        let r = Param::CompRatio.range();
        assert_eq!(r.clamp(0.0), 1.0);
        assert_eq!(r.clamp(100.0), 20.0);
        assert_eq!(r.clamp(f32::INFINITY), 20.0);
        assert_eq!(r.clamp(3.5), 3.5);
        assert_eq!(r.clamp(f32::NAN), 1.0);
    }

    /// `src/generated/dsp-params.json` is the frontend's copy of this table.
    /// Regenerate it with `KLAAR_WRITE_DSP_PARAMS=1 cargo test dsp_params_json`.
    #[test]
    fn dsp_params_json_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../src/generated/dsp-params.json");
        let expected = format!(
            "{}\n",
            serde_json::to_string_pretty(&frontend_table()).expect("table serialises")
        );
        if std::env::var_os("KLAAR_WRITE_DSP_PARAMS").is_some() {
            std::fs::create_dir_all(path.parent().expect("has a parent")).expect("create dir");
            std::fs::write(&path, &expected).expect("write dsp-params.json");
            return;
        }
        let actual = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            actual == expected,
            "{} is stale; regenerate it with \
             `KLAAR_WRITE_DSP_PARAMS=1 cargo test dsp_params_json` in src-tauri",
            path.display()
        );
    }
}
