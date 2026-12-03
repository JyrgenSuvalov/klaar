use crate::dsp::param_table::{self, Param};
use crate::dsp::params::FilterType;
/// Profile management — CRUD operations for named presets.
///
/// Each profile is a JSON file in `~/Library/Application Support/eu.jyrkki.Klaar/profiles/`.
/// Profiles store the complete state of all five DSP effects (gate, EQ, de-esser,
/// compressor, limiter) plus bypass states.
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

// ────────────────────────────────────────────────────────────────────────────
// Effect parameter structs (serialisable snapshot of DspParams atomics)
// ────────────────────────────────────────────────────────────────────────────

// Every struct takes container-level `#[serde(default)]`: a field missing from
// a profile file gets its `Default`, which comes from `dsp::param_table`.

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", default)]
pub struct NoiseGateParams {
    pub threshold: f32,
    pub attack: f32,
    pub release: f32,
    pub range: f32,
    pub bypassed: bool,
}

impl Default for NoiseGateParams {
    fn default() -> Self {
        Self {
            threshold: Param::GateThreshold.default_value(),
            attack: Param::GateAttack.default_value(),
            release: Param::GateRelease.default_value(),
            range: Param::GateRange.default_value(),
            bypassed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", default)]
pub struct EqBandData {
    pub enabled: bool,
    #[serde(deserialize_with = "FilterType::deserialize_or_bell")]
    pub filter_type: FilterType,
    pub frequency: f32,
    pub gain: f32,
    pub q: f32,
}

/// A generic band: an enabled, flat bell.
impl Default for EqBandData {
    fn default() -> Self {
        Self {
            enabled: true,
            filter_type: FilterType::Bell,
            frequency: param_table::EQ_FREQUENCY.default,
            gain: param_table::EQ_GAIN.default,
            q: param_table::EQ_Q.default,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", default)]
pub struct EqParams {
    pub bands: Vec<EqBandData>,
    pub bypassed: bool,
}

/// Flat bands at each band's home frequency.
impl Default for EqParams {
    fn default() -> Self {
        Self {
            bands: param_table::EQ_DEFAULT_FREQUENCIES
                .iter()
                .map(|&frequency| EqBandData {
                    frequency,
                    ..EqBandData::default()
                })
                .collect(),
            bypassed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", default)]
pub struct DeEsserParams {
    pub frequency: f32,
    pub threshold: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub bypassed: bool,
    // v1 profiles may contain a `"reduction": <f32>` field that v2 doesn't
    // have — serde silently drops it (no `deny_unknown_fields`), and
    // `migrate_v1_to_v2` resets ratio/attack/release to their defaults when
    // version < 2. The `listen` flag is never serialised — it is a transient
    // runtime aid.
}

impl Default for DeEsserParams {
    fn default() -> Self {
        Self {
            frequency: Param::DeEsserFrequency.default_value(),
            threshold: Param::DeEsserThreshold.default_value(),
            ratio: Param::DeEsserRatio.default_value(),
            attack_ms: Param::DeEsserAttack.default_value(),
            release_ms: Param::DeEsserRelease.default_value(),
            bypassed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", default)]
pub struct CompressorParams {
    pub threshold: f32,
    pub ratio: f32,
    pub attack: f32,
    pub release: f32,
    pub makeup_gain: f32,
    pub bypassed: bool,
}

impl Default for CompressorParams {
    fn default() -> Self {
        Self {
            threshold: Param::CompThreshold.default_value(),
            ratio: Param::CompRatio.default_value(),
            attack: Param::CompAttack.default_value(),
            release: Param::CompRelease.default_value(),
            makeup_gain: Param::CompMakeup.default_value(),
            bypassed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", default)]
pub struct LimiterParams {
    pub ceiling: f32,
    pub release: f32,
    pub bypassed: bool,
}

impl Default for LimiterParams {
    fn default() -> Self {
        Self {
            ceiling: Param::LimiterCeiling.default_value(),
            release: Param::LimiterRelease.default_value(),
            bypassed: false,
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Profile & ProfileSummary
// ────────────────────────────────────────────────────────────────────────────

/// Complete profile — all effect parameters plus metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: u32,
    pub created_at: String,
    pub updated_at: String,

    #[serde(default)]
    pub noise_gate: NoiseGateParams,
    #[serde(default)]
    pub eq: EqParams,
    #[serde(default)]
    pub de_esser: DeEsserParams,
    #[serde(default)]
    pub compressor: CompressorParams,
    #[serde(default)]
    pub limiter: LimiterParams,
}

fn default_version() -> u32 {
    1
}

/// Current profile schema version. Bumped to 2 by change
/// `improve-deesser-tweaking` (de-esser parameter rework: replaced
/// `reduction` with `ratio`, added `attack`/`release`).
pub const CURRENT_PROFILE_VERSION: u32 = 2;

/// Lightweight summary for listing profiles without loading full data.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub updated_at: String,
}

impl From<&Profile> for ProfileSummary {
    fn from(p: &Profile) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            updated_at: p.updated_at.clone(),
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// All-params snapshot (used for batch get/set between engine and profiles)
// ────────────────────────────────────────────────────────────────────────────

/// A complete snapshot of all DSP parameters — used for profile save/load.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AllDspParams {
    pub noise_gate: NoiseGateParams,
    pub eq: EqParams,
    pub de_esser: DeEsserParams,
    pub compressor: CompressorParams,
    pub limiter: LimiterParams,
}

/// The profile field holding each scalar parameter, as `&` or `&mut`.
macro_rules! scalar_field {
    ($all:expr, $p:expr, $($borrow:tt)+) => {
        match $p {
            Param::GateThreshold    => $($borrow)+ $all.noise_gate.threshold,
            Param::GateAttack       => $($borrow)+ $all.noise_gate.attack,
            Param::GateRelease      => $($borrow)+ $all.noise_gate.release,
            Param::GateRange        => $($borrow)+ $all.noise_gate.range,
            Param::DeEsserFrequency => $($borrow)+ $all.de_esser.frequency,
            Param::DeEsserThreshold => $($borrow)+ $all.de_esser.threshold,
            Param::DeEsserRatio     => $($borrow)+ $all.de_esser.ratio,
            Param::DeEsserAttack    => $($borrow)+ $all.de_esser.attack_ms,
            Param::DeEsserRelease   => $($borrow)+ $all.de_esser.release_ms,
            Param::CompThreshold    => $($borrow)+ $all.compressor.threshold,
            Param::CompRatio        => $($borrow)+ $all.compressor.ratio,
            Param::CompAttack       => $($borrow)+ $all.compressor.attack,
            Param::CompRelease      => $($borrow)+ $all.compressor.release,
            Param::CompMakeup       => $($borrow)+ $all.compressor.makeup_gain,
            Param::LimiterCeiling   => $($borrow)+ $all.limiter.ceiling,
            Param::LimiterRelease   => $($borrow)+ $all.limiter.release,
        }
    };
}

impl AllDspParams {
    /// The value of a scalar parameter.
    pub fn scalar(&self, p: Param) -> f32 {
        *scalar_field!(self, p, &)
    }

    /// The profile field holding a scalar parameter.
    pub fn scalar_mut(&mut self, p: Param) -> &mut f32 {
        scalar_field!(self, p, &mut)
    }
}

impl Profile {
    /// Extract the DSP parameters portion of this profile.
    pub fn dsp_params(&self) -> AllDspParams {
        AllDspParams {
            noise_gate: self.noise_gate.clone(),
            eq: self.eq.clone(),
            de_esser: self.de_esser.clone(),
            compressor: self.compressor.clone(),
            limiter: self.limiter.clone(),
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Migration
// ────────────────────────────────────────────────────────────────────────────

/// Migrate a profile struct from any older schema to `CURRENT_PROFILE_VERSION`.
///
/// v1 → v2 (change `improve-deesser-tweaking`): the de-esser `reduction` cap
/// (0–20 dB) was replaced by a Compressor-style `ratio` (1.0–10.0). The two
/// formulas do not translate cleanly, so we discard any old reduction value
/// (serde already dropped it on deserialise — there is no field to read) and
/// substitute the defaults for ratio/attack/release. Operators with carefully
/// tuned old profiles will need to re-tune; this is documented in the design.
pub(crate) fn migrate_profile(profile: &mut Profile) {
    if profile.version < 2 {
        log::info!(
            "Migrating profile id={} '{}' from v{} → v2: de-esser ratio/attack/release reset to defaults",
            profile.id,
            profile.name,
            profile.version
        );
        profile.de_esser.ratio = Param::DeEsserRatio.default_value();
        profile.de_esser.attack_ms = Param::DeEsserAttack.default_value();
        profile.de_esser.release_ms = Param::DeEsserRelease.default_value();
        profile.version = 2;
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Starter profile
// ────────────────────────────────────────────────────────────────────────────

/// The "Default" profile created on first launch: a usable voice chain (each
/// parameter's `reset` value in `param_table`, the flat default EQ), unlike
/// the transparent engine defaults. Every effect but the limiter starts
/// bypassed, so nothing changes until the user opts in; the limiter stays
/// active for safety.
pub(crate) fn starter_params() -> AllDspParams {
    let mut p = AllDspParams::default();
    for d in &param_table::SCALAR_PARAMS {
        *p.scalar_mut(d.param) = d.range.reset;
    }
    p.noise_gate.bypassed = true;
    p.eq.bypassed = true;
    p.de_esser.bypassed = true;
    p.compressor.bypassed = true;
    p.limiter.bypassed = false;
    p
}

// ────────────────────────────────────────────────────────────────────────────
// ProfileManager
// ────────────────────────────────────────────────────────────────────────────

pub struct ProfileManager {
    profiles_dir: PathBuf,
}

impl ProfileManager {
    /// Create a new ProfileManager, ensuring the profiles directory exists.
    pub fn new(app_data_dir: &std::path::Path) -> Result<Self, String> {
        let profiles_dir = app_data_dir.join("profiles");
        fs::create_dir_all(&profiles_dir)
            .map_err(|e| format!("Failed to create profiles directory: {e}"))?;
        Ok(Self { profiles_dir })
    }

    /// List all valid profiles, sorted by updatedAt descending.
    pub fn list(&self) -> Result<Vec<ProfileSummary>, String> {
        let mut summaries = Vec::new();

        let entries = fs::read_dir(&self.profiles_dir)
            .map_err(|e| format!("Failed to read profiles directory: {e}"))?;

        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    log::warn!("Skipping unreadable directory entry: {e}");
                    continue;
                }
            };

            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }

            match fs::read_to_string(&path) {
                Ok(contents) => match serde_json::from_str::<Profile>(&contents) {
                    Ok(profile) => summaries.push(ProfileSummary::from(&profile)),
                    Err(e) => {
                        log::warn!("Skipping corrupt profile {}: {e}", path.display());
                    }
                },
                Err(e) => {
                    log::warn!("Failed to read profile file {}: {e}", path.display());
                }
            }
        }

        // Sort by updatedAt descending (most recent first)
        summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(summaries)
    }

    /// Save a new profile with the given name and current DSP params.
    pub fn save(&self, name: &str, params: AllDspParams) -> Result<ProfileSummary, String> {
        const MAX_NAME_LEN: usize = 100;

        let name = name.trim();
        if name.is_empty() {
            return Err("Profile name cannot be empty".to_string());
        }
        if name.len() > MAX_NAME_LEN {
            return Err(format!(
                "Profile name must be {MAX_NAME_LEN} characters or fewer"
            ));
        }

        // Reject duplicate names — two profiles with the same name would be
        // indistinguishable in the UI dropdown.
        let existing = self.list()?;
        if existing.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
            return Err(format!("A profile named \"{name}\" already exists"));
        }

        let now = chrono::Utc::now().to_rfc3339();
        let profile = Profile {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            version: CURRENT_PROFILE_VERSION,
            created_at: now.clone(),
            updated_at: now,
            noise_gate: params.noise_gate,
            eq: params.eq,
            de_esser: params.de_esser,
            compressor: params.compressor,
            limiter: params.limiter,
        };

        self.write_profile(&profile)?;
        Ok(ProfileSummary::from(&profile))
    }

    /// Load a profile by ID.
    ///
    /// Profiles older than `CURRENT_PROFILE_VERSION` are migrated in-memory
    /// before being returned. The on-disk file is NOT rewritten — the user's
    /// next explicit `update_profile`/`save_profile` will write the v2 form.
    pub fn load(&self, id: &str) -> Result<Profile, String> {
        let path = self.profiles_dir.join(format!("{id}.json"));
        let contents = fs::read_to_string(&path).map_err(|_| format!("Profile not found: {id}"))?;
        let mut profile: Profile = serde_json::from_str(&contents)
            .map_err(|e| format!("Failed to parse profile {id}: {e}"))?;

        if profile.version < CURRENT_PROFILE_VERSION {
            migrate_profile(&mut profile);
        }
        Ok(profile)
    }

    /// Update an existing profile with new DSP params (preserves id, name, createdAt).
    pub fn update(&self, id: &str, params: AllDspParams) -> Result<ProfileSummary, String> {
        let mut profile = self.load(id)?;
        let now = chrono::Utc::now().to_rfc3339();

        profile.updated_at = now;
        profile.noise_gate = params.noise_gate;
        profile.eq = params.eq;
        profile.de_esser = params.de_esser;
        profile.compressor = params.compressor;
        profile.limiter = params.limiter;

        self.write_profile(&profile)?;
        Ok(ProfileSummary::from(&profile))
    }

    /// Delete a profile by ID.
    pub fn delete(&self, id: &str) -> Result<(), String> {
        let path = self.profiles_dir.join(format!("{id}.json"));
        if !path.exists() {
            return Err(format!("Profile not found: {id}"));
        }
        fs::remove_file(&path).map_err(|e| format!("Failed to delete profile {id}: {e}"))
    }

    /// Create a default profile if no profiles exist.
    pub fn ensure_default_profile(&self) -> Result<(), String> {
        let has_profiles = fs::read_dir(&self.profiles_dir)
            .map_err(|e| format!("Failed to read profiles directory: {e}"))?
            .any(|entry| {
                entry
                    .ok()
                    .and_then(|e| {
                        e.path()
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .map(|ext| ext == "json")
                    })
                    .unwrap_or(false)
            });

        if !has_profiles {
            log::info!("No profiles found — creating default profile");
            self.save("Default", starter_params())?;
        }

        Ok(())
    }

    // ── Internal helpers ────────────────────────────────────────────────────

    fn write_profile(&self, profile: &Profile) -> Result<(), String> {
        let path = self.profiles_dir.join(format!("{}.json", profile.id));
        let json = serde_json::to_string_pretty(profile)
            .map_err(|e| format!("Failed to serialize profile: {e}"))?;
        fs::write(&path, json).map_err(|e| format!("Failed to write profile file: {e}"))
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_manager() -> (ProfileManager, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let manager = ProfileManager::new(dir.path()).unwrap();
        (manager, dir)
    }

    #[test]
    fn save_and_load_roundtrip() {
        let (mgr, _dir) = temp_manager();
        let params = AllDspParams::default();

        let summary = mgr.save("Test Profile", params.clone()).unwrap();
        assert_eq!(summary.name, "Test Profile");

        let loaded = mgr.load(&summary.id).unwrap();
        assert_eq!(loaded.name, "Test Profile");
        assert_eq!(loaded.noise_gate, params.noise_gate);
        assert_eq!(loaded.compressor, params.compressor);
        assert_eq!(loaded.limiter, params.limiter);
    }

    #[test]
    fn list_returns_sorted_by_updated_at() {
        let (mgr, _dir) = temp_manager();
        let params = AllDspParams::default();

        let _s1 = mgr.save("First", params.clone()).unwrap();
        // Ensure different timestamp
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _s2 = mgr.save("Second", params).unwrap();

        let list = mgr.list().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Second"); // most recent first
        assert_eq!(list[1].name, "First");
    }

    #[test]
    fn empty_name_rejected() {
        let (mgr, _dir) = temp_manager();
        let result = mgr.save("", AllDspParams::default());
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("empty"));
    }

    #[test]
    fn whitespace_only_name_rejected() {
        let (mgr, _dir) = temp_manager();
        let result = mgr.save("   ", AllDspParams::default());
        assert!(result.is_err());
    }

    #[test]
    fn name_too_long_rejected() {
        let (mgr, _dir) = temp_manager();
        let long_name = "x".repeat(101);
        let result = mgr.save(&long_name, AllDspParams::default());
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("100 characters"));

        // Exactly at the limit should be accepted
        let limit_name = "y".repeat(100);
        assert!(mgr.save(&limit_name, AllDspParams::default()).is_ok());
    }

    #[test]
    fn duplicate_name_rejected() {
        let (mgr, _dir) = temp_manager();
        mgr.save("My Preset", AllDspParams::default()).unwrap();

        let result = mgr.save("My Preset", AllDspParams::default());
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("already exists"));
    }

    #[test]
    fn duplicate_name_case_insensitive() {
        let (mgr, _dir) = temp_manager();
        mgr.save("My Preset", AllDspParams::default()).unwrap();

        // Different case should still be rejected
        let result = mgr.save("MY PRESET", AllDspParams::default());
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("already exists"));
    }

    #[test]
    fn delete_removes_file() {
        let (mgr, _dir) = temp_manager();
        let summary = mgr.save("To Delete", AllDspParams::default()).unwrap();

        mgr.delete(&summary.id).unwrap();
        assert!(mgr.load(&summary.id).is_err());
        assert_eq!(mgr.list().unwrap().len(), 0);
    }

    #[test]
    fn delete_nonexistent_returns_error() {
        let (mgr, _dir) = temp_manager();
        assert!(mgr.delete("nonexistent-id").is_err());
    }

    #[test]
    fn load_nonexistent_returns_error() {
        let (mgr, _dir) = temp_manager();
        assert!(mgr.load("nonexistent-id").is_err());
    }

    #[test]
    fn corrupt_file_skipped_in_list() {
        let (mgr, dir) = temp_manager();

        // Save a valid profile
        mgr.save("Valid", AllDspParams::default()).unwrap();

        // Write a corrupt file
        let corrupt_path = dir.path().join("profiles").join("corrupt.json");
        fs::write(&corrupt_path, "not valid json {{{").unwrap();

        let list = mgr.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Valid");
    }

    #[test]
    fn update_preserves_id_and_name() {
        let (mgr, _dir) = temp_manager();
        let summary = mgr.save("Original", AllDspParams::default()).unwrap();

        let new_params = AllDspParams {
            compressor: CompressorParams {
                threshold: -20.0,
                ratio: 4.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let updated = mgr.update(&summary.id, new_params).unwrap();
        assert_eq!(updated.id, summary.id);
        assert_eq!(updated.name, "Original");

        let loaded = mgr.load(&summary.id).unwrap();
        assert_eq!(loaded.compressor.threshold, -20.0);
        assert_eq!(loaded.compressor.ratio, 4.0);
    }

    #[test]
    fn ensure_default_creates_when_empty() {
        let (mgr, _dir) = temp_manager();

        mgr.ensure_default_profile().unwrap();

        let list = mgr.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Default");

        let profile = mgr.load(&list[0].id).unwrap();
        assert_eq!(profile.noise_gate.threshold, -40.0);
        assert_eq!(profile.limiter.ceiling, -1.0);
        assert!(!profile.limiter.bypassed); // limiter active for safety
    }

    #[test]
    fn ensure_default_noop_when_profiles_exist() {
        let (mgr, _dir) = temp_manager();

        mgr.save("Existing", AllDspParams::default()).unwrap();
        mgr.ensure_default_profile().unwrap();

        let list = mgr.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Existing");
    }

    #[test]
    fn profile_deserialize_with_missing_fields() {
        // Simulate loading a profile saved by an older version missing some fields
        let json = r#"{
            "id": "test-id",
            "name": "Old Profile",
            "createdAt": "2025-01-01T00:00:00Z",
            "updatedAt": "2025-01-01T00:00:00Z"
        }"#;

        let profile: Profile = serde_json::from_str(json).unwrap();
        assert_eq!(profile.version, 1);
        assert_eq!(profile.noise_gate, NoiseGateParams::default());
        assert_eq!(profile.compressor, CompressorParams::default());
    }

    /// A hand-edited or newer profile naming a filter type this build
    /// doesn't offer still loads, with that band as a bell. That includes
    /// the de-esser's internal band-pass.
    #[test]
    fn unknown_filter_type_loads_as_bell() {
        for name in ["bandStop", "bandPass", "unknown", "HighPass", ""] {
            let json = format!(
                r#"{{ "enabled": true, "filterType": "{name}", "frequency": 1000.0, "gain": 0.0, "q": 1.0 }}"#
            );
            let band: EqBandData = serde_json::from_str(&json).unwrap();
            assert_eq!(band.filter_type, FilterType::Bell, "{name}");
        }
        // A filter type that isn't a string at all is still a corrupt file.
        assert!(serde_json::from_str::<EqBandData>(r#"{ "filterType": 3 }"#).is_err());
    }

    /// A v1 profile JSON containing the obsolete `reduction` field
    /// must load without error, the `reduction` value must be discarded, and
    /// the de-esser ratio/attack/release must take their v2 defaults when
    /// applied to a `DspParams`.
    #[test]
    fn v1_profile_with_reduction_migrates_to_v2_defaults() {
        use crate::dsp::DspParams;

        let (mgr, dir) = temp_manager();

        // Hand-craft a v1 fixture with the obsolete `reduction` field.
        let v1_json = r#"{
            "id": "legacy-1",
            "name": "Legacy v1",
            "version": 1,
            "createdAt": "2025-01-01T00:00:00Z",
            "updatedAt": "2025-01-01T00:00:00Z",
            "deEsser": {
                "frequency": 7500.0,
                "threshold": -18.0,
                "reduction": 12.0,
                "bypassed": false
            }
        }"#;
        let path = dir.path().join("profiles").join("legacy-1.json");
        fs::write(&path, v1_json).unwrap();

        // Load — migration runs in-memory.
        let loaded = mgr.load("legacy-1").unwrap();
        assert_eq!(loaded.version, 2, "version must be bumped in-memory");
        assert_eq!(loaded.de_esser.ratio, 4.0);
        assert_eq!(loaded.de_esser.attack_ms, 1.0);
        assert_eq!(loaded.de_esser.release_ms, 50.0);
        // Frequency/threshold/bypassed are preserved across migration.
        assert_eq!(loaded.de_esser.frequency, 7500.0);
        assert_eq!(loaded.de_esser.threshold, -18.0);
        assert!(!loaded.de_esser.bypassed);

        // Apply to a fresh DspParams and confirm engine atomics match.
        let dsp = DspParams::new();
        dsp.set_all_params(&loaded.dsp_params());
        assert_eq!(dsp.deesser_ratio(), 4.0);
        assert_eq!(dsp.deesser_attack_ms(), 1.0);
        assert_eq!(dsp.deesser_release_ms(), 50.0);
        assert_eq!(dsp.deesser_frequency(), 7500.0);
        assert_eq!(dsp.deesser_threshold(), -18.0);
    }

    /// A v2 profile saved and loaded back must produce identical
    /// engine state. Round-trips through DspParams → AllDspParams → save →
    /// load → set_all_params and asserts the second snapshot matches the first.
    #[test]
    fn v2_save_load_roundtrip_preserves_engine_state() {
        use crate::dsp::DspParams;

        let (mgr, _dir) = temp_manager();

        // Stage a non-default engine state.
        let dsp = DspParams::new();
        let initial = AllDspParams {
            de_esser: DeEsserParams {
                frequency: 8200.0,
                threshold: -12.5,
                ratio: 6.5,
                attack_ms: 2.5,
                release_ms: 120.0,
                bypassed: false,
            },
            compressor: CompressorParams {
                threshold: -22.0,
                ratio: 3.5,
                attack: 8.0,
                release: 180.0,
                makeup_gain: 4.0,
                bypassed: false,
            },
            limiter: LimiterParams {
                ceiling: -0.5,
                release: 30.0,
                bypassed: false,
            },
            ..Default::default()
        };
        dsp.set_all_params(&initial);

        // Save → load via the on-disk path.
        let summary = mgr.save("Roundtrip", dsp.get_all_params()).unwrap();
        let loaded = mgr.load(&summary.id).unwrap();
        assert_eq!(loaded.version, CURRENT_PROFILE_VERSION);

        // Apply loaded params to a fresh DspParams and compare snapshots.
        let dsp2 = DspParams::new();
        dsp2.set_all_params(&loaded.dsp_params());

        let before = dsp.get_all_params();
        let after = dsp2.get_all_params();
        assert_eq!(before.noise_gate, after.noise_gate);
        assert_eq!(before.eq, after.eq);
        assert_eq!(before.de_esser, after.de_esser);
        assert_eq!(before.compressor, after.compressor);
        assert_eq!(before.limiter, after.limiter);
    }

    /// A profile file exactly as this version writes it (v2, every field
    /// present) must load unchanged, with no default filling anything in.
    #[test]
    fn existing_v2_profile_file_loads_unchanged() {
        let (mgr, dir) = temp_manager();
        let json = r#"{
  "id": "on-disk",
  "name": "Podcast",
  "version": 2,
  "createdAt": "2026-01-01T00:00:00+00:00",
  "updatedAt": "2026-01-02T00:00:00+00:00",
  "noiseGate": { "threshold": -45.0, "attack": 2.0, "release": 150.0, "range": -30.0, "bypassed": false },
  "eq": {
    "bands": [
      { "enabled": true, "filterType": "highPass48", "frequency": 90.0, "gain": 0.0, "q": 0.707 },
      { "enabled": false, "filterType": "lowShelf", "frequency": 200.0, "gain": -3.0, "q": 1.0 },
      { "enabled": true, "filterType": "bell", "frequency": 500.0, "gain": 0.0, "q": 1.0 },
      { "enabled": true, "filterType": "bell", "frequency": 1000.0, "gain": 2.5, "q": 1.4 },
      { "enabled": true, "filterType": "bell", "frequency": 2500.0, "gain": 0.0, "q": 1.0 },
      { "enabled": true, "filterType": "highShelf", "frequency": 5000.0, "gain": 1.5, "q": 1.0 },
      { "enabled": true, "filterType": "bell", "frequency": 10000.0, "gain": 0.0, "q": 1.0 },
      { "enabled": true, "filterType": "lowPass", "frequency": 16000.0, "gain": 0.0, "q": 0.707 }
    ],
    "bypassed": true
  },
  "deEsser": { "frequency": 7000.0, "threshold": -25.0, "ratio": 5.0, "attackMs": 0.5, "releaseMs": 80.0, "bypassed": false },
  "compressor": { "threshold": -20.0, "ratio": 3.0, "attack": 8.0, "release": 120.0, "makeupGain": 4.0, "bypassed": false },
  "limiter": { "ceiling": -1.5, "release": 40.0, "bypassed": false }
}"#;
        fs::write(dir.path().join("profiles").join("on-disk.json"), json).unwrap();

        let p = mgr.load("on-disk").unwrap();
        assert_eq!(p.version, 2);
        assert_eq!(
            p.noise_gate,
            NoiseGateParams {
                threshold: -45.0,
                attack: 2.0,
                release: 150.0,
                range: -30.0,
                bypassed: false
            }
        );
        assert!(p.eq.bypassed);
        assert_eq!(p.eq.bands.len(), 8);
        assert_eq!(
            p.eq.bands[0],
            EqBandData {
                enabled: true,
                filter_type: FilterType::HighPass48,
                frequency: 90.0,
                gain: 0.0,
                q: 0.707
            }
        );
        assert_eq!(
            p.eq.bands[1],
            EqBandData {
                enabled: false,
                filter_type: FilterType::LowShelf,
                frequency: 200.0,
                gain: -3.0,
                q: 1.0
            }
        );
        assert_eq!(
            p.de_esser,
            DeEsserParams {
                frequency: 7000.0,
                threshold: -25.0,
                ratio: 5.0,
                attack_ms: 0.5,
                release_ms: 80.0,
                bypassed: false
            }
        );
        assert_eq!(
            p.compressor,
            CompressorParams {
                threshold: -20.0,
                ratio: 3.0,
                attack: 8.0,
                release: 120.0,
                makeup_gain: 4.0,
                bypassed: false
            }
        );
        assert_eq!(
            p.limiter,
            LimiterParams {
                ceiling: -1.5,
                release: 40.0,
                bypassed: false
            }
        );

        // Writing it back keeps the on-disk field names.
        mgr.update("on-disk", p.dsp_params()).unwrap();
        let written: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("profiles").join("on-disk.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(written["deEsser"]["attackMs"], 0.5);
        assert_eq!(written["compressor"]["makeupGain"], 4.0);
        assert_eq!(written["eq"]["bands"][0]["filterType"], "highPass48");
    }

    /// Fields missing from a file take the engine's defaults.
    #[test]
    fn missing_fields_take_the_engine_defaults() {
        let json = r#"{ "id": "x", "name": "x", "createdAt": "", "updatedAt": "",
                        "deEsser": { "frequency": 7000.0 }, "eq": { "bands": [ { "gain": 3.0 } ] } }"#;
        let p: Profile = serde_json::from_str(json).unwrap();
        assert_eq!(p.de_esser.frequency, 7000.0);
        assert_eq!(p.de_esser.threshold, -20.0);
        assert_eq!(p.de_esser.ratio, 4.0);
        assert_eq!(
            p.eq.bands,
            vec![EqBandData {
                gain: 3.0,
                ..EqBandData::default()
            }]
        );
        assert_eq!(p.eq.bands[0].frequency, 1000.0);
        assert_eq!(p.limiter, LimiterParams::default());
    }

    #[test]
    fn profile_defaults_match_the_engine_cold_start() {
        let engine = crate::dsp::DspParams::new().get_all_params();
        let profile = AllDspParams::default();
        assert_eq!(engine.noise_gate, profile.noise_gate);
        assert_eq!(engine.eq, profile.eq);
        assert_eq!(engine.de_esser, profile.de_esser);
        assert_eq!(engine.compressor, profile.compressor);
        assert_eq!(engine.limiter, profile.limiter);
    }

    #[test]
    fn starter_profile_is_the_bypassed_voice_chain() {
        let s = starter_params();
        assert_eq!(
            s.noise_gate,
            NoiseGateParams {
                threshold: -40.0,
                attack: 5.0,
                release: 50.0,
                range: -60.0,
                bypassed: true
            }
        );
        assert_eq!(
            s.eq,
            EqParams {
                bypassed: true,
                ..EqParams::default()
            }
        );
        assert_eq!(
            s.de_esser,
            DeEsserParams {
                frequency: 6000.0,
                threshold: -20.0,
                ratio: 4.0,
                attack_ms: 1.0,
                release_ms: 50.0,
                bypassed: true
            }
        );
        assert_eq!(
            s.compressor,
            CompressorParams {
                threshold: -18.0,
                ratio: 3.0,
                attack: 10.0,
                release: 100.0,
                makeup_gain: 0.0,
                bypassed: true
            }
        );
        assert_eq!(
            s.limiter,
            LimiterParams {
                ceiling: -1.0,
                release: 50.0,
                bypassed: false
            }
        );
    }

    /// The profile names of every filter type a band can hold.
    #[test]
    fn filter_type_names_in_profiles() {
        use FilterType::*;
        let names = [
            (Bell, "bell"),
            (HighPass, "highPass"),
            (LowPass, "lowPass"),
            (HighShelf, "highShelf"),
            (LowShelf, "lowShelf"),
            (HighPass48, "highPass48"),
            (LowPass48, "lowPass48"),
        ];
        for (filter_type, name) in names {
            let band = EqBandData {
                filter_type,
                ..Default::default()
            };
            let json = serde_json::to_value(&band).unwrap();
            assert_eq!(json["filterType"], name);
            let restored: EqBandData = serde_json::from_value(json).unwrap();
            assert_eq!(restored.filter_type, filter_type);
        }
        assert!(
            serde_json::to_string(&BandPass).is_err(),
            "internal type has no profile name"
        );
    }

    /// A profile file as the app writes it reads back and writes out
    /// byte-for-byte the same.
    #[test]
    fn profile_file_round_trips_byte_for_byte() {
        let (mgr, dir) = temp_manager();
        let path = dir.path().join("profiles").join("bytes.json");
        let json = r#"{
  "id": "bytes",
  "name": "Voice",
  "version": 2,
  "createdAt": "2026-01-01T00:00:00+00:00",
  "updatedAt": "2026-01-02T00:00:00+00:00",
  "noiseGate": {
    "threshold": -45.0,
    "attack": 2.0,
    "release": 150.0,
    "range": -30.0,
    "bypassed": false
  },
  "eq": {
    "bands": [
      {
        "enabled": true,
        "filterType": "highPass48",
        "frequency": 90.0,
        "gain": 0.0,
        "q": 0.707
      },
      {
        "enabled": false,
        "filterType": "lowShelf",
        "frequency": 200.0,
        "gain": -3.0,
        "q": 1.0
      },
      {
        "enabled": true,
        "filterType": "bell",
        "frequency": 1000.0,
        "gain": 2.5,
        "q": 1.4
      },
      {
        "enabled": true,
        "filterType": "highShelf",
        "frequency": 5000.0,
        "gain": 1.5,
        "q": 1.0
      },
      {
        "enabled": true,
        "filterType": "highPass",
        "frequency": 60.0,
        "gain": 0.0,
        "q": 0.707
      },
      {
        "enabled": true,
        "filterType": "lowPass",
        "frequency": 16000.0,
        "gain": 0.0,
        "q": 0.707
      },
      {
        "enabled": true,
        "filterType": "lowPass48",
        "frequency": 18000.0,
        "gain": 0.0,
        "q": 0.707
      }
    ],
    "bypassed": true
  },
  "deEsser": {
    "frequency": 7000.0,
    "threshold": -25.0,
    "ratio": 5.0,
    "attackMs": 0.5,
    "releaseMs": 80.0,
    "bypassed": false
  },
  "compressor": {
    "threshold": -20.0,
    "ratio": 3.0,
    "attack": 8.0,
    "release": 120.0,
    "makeupGain": 4.0,
    "bypassed": false
  },
  "limiter": {
    "ceiling": -1.5,
    "release": 40.0,
    "bypassed": false
  }
}"#;
        fs::write(&path, json).unwrap();
        let profile = mgr.load("bytes").unwrap();
        mgr.write_profile(&profile).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), json);
    }
}
