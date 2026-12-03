//! Tauri IPC command handlers for Klaar: devices, engine lifecycle, DSP
//! parameters, meters, profiles, settings and record/playback. Driver,
//! mute and system/onboarding commands live in the submodules below; the
//! registered set is the `generate_handler!` list in `lib.rs`.
pub mod driver;
pub mod mute;
pub mod system;

use crate::audio_engine::AudioEngine;
use crate::device_manager::{self, AudioDevice};
use crate::device_monitor::DeviceMonitor;
use crate::dsp::params::FilterType;
use crate::dsp::spectrum::SpectrumReader;
use crate::dsp::DspParams;
use crate::engine_error::EngineError;
use crate::engine_state::{AudioEngineState, MeterData};
use crate::profile_manager::{AllDspParams, ProfileManager, ProfileSummary};
use crate::recording_manager::RecordingManager;
use crate::settings_manager::{AppSettings, SettingsManager};
use crate::tray::{set_tray_state, TrayState};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

/// Event telling the frontend the engine stopped because a device it was
/// using went away (or changed format). The frontend shows the
/// disconnected banner and auto-reconnects when the devices come back.
pub const DEVICE_DISCONNECTED_EVENT: &str = "audio://device-disconnected";

// ────────────────────────────────────────────────────────────────────────────
// App state managed by Tauri
// ────────────────────────────────────────────────────────────────────────────

/// Tauri-managed state wrapping the audio engine behind a Mutex.
///
/// The `engine` Mutex is the engine lifecycle lock: starting, stopping and
/// the `spectrum_reader` / `monitor` / `running` / `run_generation`
/// bookkeeping all happen while holding it, so they can never disagree.
/// Nothing that dispatches to the main thread (tray, menus, windows) may run
/// while it is held, and main-thread code never takes it — `is_running`
/// reads the `running` mirror instead. Either rule alone prevents the
/// main-thread/engine-lock deadlock; both keep the main thread responsive
/// while CoreAudio is slow to start.
///
/// The selected input lives in `SettingsManager` (`input_device_id`); the
/// devices actually in use live in the running `AudioEngine`.
pub struct EngineHandle {
    engine: Mutex<AudioEngine>,
    monitor: Mutex<Option<DeviceMonitor>>,
    pub state: Arc<AudioEngineState>,
    pub dsp_params: Arc<DspParams>,
    /// Spectrum reader — created when engine starts, None when stopped.
    /// Never locked by the audio thread. Lock order: `engine` before this.
    pub spectrum_reader: Mutex<Option<SpectrumReader>>,
    /// Mirror of `engine.is_running()`, written only under the engine lock.
    running: AtomicBool,
    /// Incremented under the engine lock on every successful start, so an
    /// asynchronous observer of one run (the device monitor, the device
    /// listeners) can stop that run without stopping a newer one.
    run_generation: AtomicU64,
    /// One-shot flag: `true` when `tauri-plugin-global-shortcut` failed to
    /// register `Ctrl+Shift+M` at startup (typically because another app
    /// already owns the chord). Read-and-clear via `get_hotkey_warning`;
    /// the frontend surfaces a toast on the next config-window mount, then
    /// the flag is cleared so subsequent mounts don't re-show the warning.
    pub hotkey_registration_failed: AtomicBool,
}

/// Why the engine was stopped from the backend. Every reason is a device
/// problem the frontend must hear about, so every stop emits
/// [`DEVICE_DISCONNECTED_EVENT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// An in-use device disappeared from the device list.
    DeviceRemoved,
    /// An in-use device reported itself as no longer alive.
    DeviceDied,
    /// An in-use device's nominal sample rate no longer matches the engine.
    SampleRateChanged,
}

/// The devices and identity of the run that is currently live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSnapshot {
    pub generation: u64,
    pub input_uid: String,
    pub output_uid: String,
    pub sample_rate: u32,
}

impl EngineHandle {
    pub fn new(state: Arc<AudioEngineState>, dsp_params: Arc<DspParams>) -> Self {
        Self {
            engine: Mutex::new(AudioEngine::new(state.clone(), dsp_params.clone())),
            monitor: Mutex::new(None),
            state,
            dsp_params,
            spectrum_reader: Mutex::new(None),
            running: AtomicBool::new(false),
            run_generation: AtomicU64::new(0),
            hotkey_registration_failed: AtomicBool::new(false),
        }
    }

    /// Whether the engine is running. Lock-free; safe on the main thread.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// The live run, or `None` when the engine is stopped.
    pub fn running_snapshot(&self) -> Option<RunSnapshot> {
        let engine = self.engine.lock().unwrap_or_else(|e| e.into_inner());
        if !engine.is_running() {
            return None;
        }
        Some(RunSnapshot {
            generation: self.run_generation.load(Ordering::Acquire),
            input_uid: engine.input_device_uid.clone()?,
            output_uid: engine.output_device_uid.clone()?,
            sample_rate: engine.current_sample_rate()?,
        })
    }

    /// Record a successful start. Caller holds the engine lock.
    fn mark_started_locked(&self, spectrum_reader: SpectrumReader) -> u64 {
        *self
            .spectrum_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(spectrum_reader);
        self.running.store(true, Ordering::Release);
        self.run_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Drop everything tied to a run. Caller holds the engine lock and has
    /// already stopped (or failed to start) the engine.
    fn clear_run_locked(&self) {
        *self
            .spectrum_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.monitor.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.running.store(false, Ordering::Release);
    }

    /// Stop the engine if it is running and, when `generation` is given,
    /// still on that run. Returns whether a running engine was stopped.
    /// Takes no Tauri action, so it is safe under any caller.
    fn stop_engine_if(&self, generation: Option<u64>) -> bool {
        let mut engine = self.engine.lock().unwrap_or_else(|e| e.into_inner());
        if !self.running.load(Ordering::Acquire) {
            return false;
        }
        if generation.is_some_and(|g| g != self.run_generation.load(Ordering::Acquire)) {
            return false;
        }
        engine.stop();
        self.clear_run_locked();
        true
    }

    /// The single "engine stopped because of a device problem" routine:
    /// stops the engine (only the run `generation` if given), clears the
    /// spectrum reader and device monitor, turns the tray red and tells the
    /// frontend. A no-op when the engine is already stopped or a newer run
    /// has replaced `generation`. Must not be called with the engine lock
    /// held.
    pub fn stop<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        generation: Option<u64>,
        reason: StopReason,
    ) -> bool {
        if !self.stop_engine_if(generation) {
            return false;
        }
        log::warn!("Audio engine stopped: {reason:?}");
        set_tray_state(app, TrayState::Red);
        let _ = app.emit(DEVICE_DISCONNECTED_EVENT, ());
        true
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Device enumeration
// ────────────────────────────────────────────────────────────────────────────

// Enumeration walks every CoreAudio device; `async` runs it on the blocking
// pool instead of the main thread.
#[tauri::command(async)]
pub fn list_input_devices() -> Result<Vec<AudioDevice>, String> {
    device_manager::list_input_devices()
}

#[tauri::command(async)]
pub fn list_output_devices() -> Result<Vec<AudioDevice>, String> {
    device_manager::list_output_devices()
}

// ────────────────────────────────────────────────────────────────────────────
// Device selection
// ────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn set_input_device<R: Runtime>(
    uid: String,
    app: AppHandle<R>,
    handle: State<'_, EngineHandle>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<bool, EngineError> {
    device_manager::validate_device_uid(&uid, true)?;

    // The selection is the user's intent and is kept even if the engine then
    // fails to start: a later reconnect (sample-rate recovery, devices
    // coming back) must retry this device, not the previous one.
    log::info!("Input device selected: {uid}");
    if let Err(e) = settings_mgr.update(|s| s.input_device_id = Some(uid.clone())) {
        log::warn!("Failed to persist input device to settings: {e}");
    }

    try_start_engine(&app, &handle, Some(uid)).await
}

// There is no output selector: the engine is hard-routed to the Klaar
// virtual driver UID (see `commands::driver::KLAAR_DRIVER_UID`).

// ────────────────────────────────────────────────────────────────────────────
// Processing toggle
// ────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn set_processing_enabled<R: Runtime>(
    enabled: bool,
    app: AppHandle<R>,
    handle: State<'_, EngineHandle>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<(), String> {
    log::info!(
        "Processing {}",
        if enabled { "enabled" } else { "disabled" }
    );
    handle
        .state
        .processing_enabled
        .store(enabled, Ordering::Relaxed);

    // Persist to settings
    if let Err(e) = settings_mgr.update(|s| s.processing_enabled = enabled) {
        log::warn!("Failed to persist processing state to settings: {e}");
    }

    set_tray_state(&app, engine_tray_state(handle.is_running(), enabled));

    Ok(())
}

// ────────────────────────────────────────────────────────────────────────────
// Meters
// ────────────────────────────────────────────────────────────────────────────
//
// NOTE: `get_meters` and `get_spectrum` are kept as separate IPC endpoints
// (rather than a combined `get_visualization_data`) because they serve
// different UI consumers with independent lifecycles:
//   - `get_meters` is polled by the engine store for level/GR meters
//   - `get_spectrum` is polled by the EQ canvas at its own RAF cadence
// Separate endpoints allow independent polling rates and simpler ownership.
// The IPC overhead of two calls (~0.3ms each) is negligible.

#[tauri::command]
pub fn get_meters(handle: State<'_, EngineHandle>) -> MeterData {
    let s = &handle.state;
    // Relaxed ordering is sufficient here — these are independent single-word
    // reads of display-only values where stale-by-one-frame is acceptable.
    // No happens-before relationship with the audio thread's Relaxed stores
    // is required.
    MeterData {
        input_level: f32::from_bits(s.input_level_peak.load(Ordering::Relaxed)),
        output_level: f32::from_bits(s.output_level_peak.load(Ordering::Relaxed)),
        gate_reduction: f32::from_bits(s.gate_reduction.load(Ordering::Relaxed)),
        de_esser_reduction: f32::from_bits(s.deesser_reduction.load(Ordering::Relaxed)),
        de_esser_sidechain_db: f32::from_bits(s.deesser_sidechain_db.load(Ordering::Relaxed)),
        compressor_reduction: f32::from_bits(s.comp_reduction.load(Ordering::Relaxed)),
        limiter_reduction: f32::from_bits(s.limiter_reduction.load(Ordering::Relaxed)),
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Spectrum
// ────────────────────────────────────────────────────────────────────────────

/// Response for the `get_spectrum` IPC command.
#[derive(Debug, Clone, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SpectrumData {
    /// 256 smoothed dB values, each from the analyser floor (`DB_FLOOR`,
    /// -80 dB) to 0 dB.
    pub bins: Vec<f32>,
}

#[tauri::command]
pub fn get_spectrum(handle: State<'_, EngineHandle>) -> SpectrumData {
    let mut reader_guard = handle.spectrum_reader.lock().unwrap();
    match reader_guard.as_mut() {
        Some(reader) => {
            let bins = reader.get_spectrum().to_vec();
            SpectrumData { bins }
        }
        None => {
            // Engine not running — return floor values
            SpectrumData {
                bins: vec![crate::dsp::spectrum::DB_FLOOR; crate::dsp::spectrum::SPECTRUM_BINS],
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Internal helper — start engine when an input device is selected
// ────────────────────────────────────────────────────────────────────────────

/// What `try_start_engine` should do before touching TCC or CoreAudio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartGate<'a> {
    /// The driver was installed or updated and the Mac has not rebooted.
    BlockedForReboot,
    /// No input device is selected yet.
    NoInput,
    /// Go ahead with this input.
    Proceed(&'a str),
}

/// Tray base state for the engine: Red when it isn't running (it was
/// expected to be), otherwise Green when processing and Yellow in
/// passthrough.
fn engine_tray_state(running: bool, processing: bool) -> TrayState {
    match (running, processing) {
        (false, _) => TrayState::Red,
        (true, true) => TrayState::Green,
        (true, false) => TrayState::Yellow,
    }
}

/// Pure pre-start decision. Emits the canonical `engine_start_blocked` INFO
/// line once per blocked attempt.
pub(crate) fn start_gate(reboot_pending: bool, input_uid: Option<&str>) -> StartGate<'_> {
    if reboot_pending {
        log::info!("engine_start_blocked: reboot_pending");
        return StartGate::BlockedForReboot;
    }
    match input_uid {
        Some(uid) => StartGate::Proceed(uid),
        None => StartGate::NoInput,
    }
}

/// Start (or restart) the engine on `input_uid` → the Klaar driver.
///
/// `Ok(true)` when the engine is running afterwards, `Ok(false)` when it was
/// deliberately not started (no input selected, reboot pending), `Err` when
/// the start was attempted and failed.
pub(crate) async fn try_start_engine<R: Runtime>(
    app: &AppHandle<R>,
    handle: &EngineHandle,
    input_uid: Option<String>,
) -> Result<bool, EngineError> {
    let in_uid = match start_gate(handle.state.is_reboot_pending(), input_uid.as_deref()) {
        StartGate::BlockedForReboot => return Ok(false),
        StartGate::NoInput => {
            log::debug!("try_start_engine: waiting for input device to be selected");
            return Ok(false);
        }
        StartGate::Proceed(uid) => uid.to_string(),
    };

    // Proactive TCC microphone gate. Must run BEFORE any CoreAudio work —
    // on macOS 12+ an un-prompted app gets `AudioUnit.start()` → noErr and
    // a callback full of zeros.
    //
    // On Deny we return early without touching CoreAudio, so a future grant
    // (via System Settings → focus-hook retry) can re-enter this function
    // with the same input.
    // The `on_prompt_resolved` callback restores focus to the Klaar window
    // after the macOS TCC prompt closes — without it, focus returns to
    // whichever app was previously frontmost and the config window slips
    // behind other windows. Reuses the same helper that fixed the analogous
    // post-install focus-loss.
    crate::macos_permissions::ensure_microphone_permission(|| {
        crate::commands::driver::refocus_main_window(app);
    })
    .await?;

    // Output is hard-routed to the Klaar virtual driver — no user selection.
    let out_uid = crate::commands::driver::KLAAR_DRIVER_UID;

    // Resolve device IDs before starting (needed for monitor).
    let input_id = device_manager::get_device_id_by_uid(&in_uid)?;
    let output_id =
        device_manager::get_device_id_by_uid(out_uid).map_err(|_| EngineError::DriverMissing)?;

    log::info!("Starting audio engine: input={in_uid}, output={out_uid}");

    // Everything under the engine lock is CoreAudio or bookkeeping; the tray
    // is only touched after the guard is dropped.
    let started = {
        let mut engine = handle.engine.lock().unwrap_or_else(|e| e.into_inner());
        match engine.start(&in_uid, out_uid) {
            Ok(spectrum_reader) => {
                let generation = handle.mark_started_locked(spectrum_reader);
                let app_for_monitor = app.clone();
                let monitor = DeviceMonitor::start(input_id, output_id, move || {
                    let handle = app_for_monitor.state::<EngineHandle>();
                    handle.stop(&app_for_monitor, Some(generation), StopReason::DeviceDied);
                });
                *handle.monitor.lock().unwrap_or_else(|e| e.into_inner()) = Some(monitor);
                Ok(())
            }
            Err(e) => {
                // `start` stops any previous run before trying, so the old
                // run's reader and monitor are stale either way.
                handle.clear_run_locked();
                Err(e)
            }
        }
    };

    if let Err(e) = started {
        log::error!("Engine start failed: {e}");
        set_tray_state(app, TrayState::Red);
        return Err(e);
    }

    let processing = handle.state.processing_enabled.load(Ordering::Relaxed);
    set_tray_state(app, engine_tray_state(true, processing));

    Ok(true)
}

// ────────────────────────────────────────────────────────────────────────────
// DSP parameter control
// ────────────────────────────────────────────────────────────────────────────

/// Set a single DSP parameter value by effect name and parameter name.
///
/// Effect and parameter names are the camelCase IPC names in
/// `dsp::param_table` (e.g. `compressor` / `makeupGain`), matching the
/// frontend's `DspState` keys; EQ bands go through `set_eq_band`. Returns
/// `Err` for an unknown name or a value outside the parameter's range
/// (NaN included), leaving the parameter unchanged.
pub(crate) fn route_param(p: &DspParams, effect: &str, param: &str, v: f32) -> Result<(), String> {
    use crate::dsp::param_table::{self, Param};

    let Some(id) = Param::find(effect, param) else {
        // The de-esser's `reduction` was replaced by `ratio`; name the
        // replacement so a stale caller fails loudly with a useful hint.
        if effect == param_table::DE_ESSER && param == "reduction" {
            return Err(
                "deEsser.reduction was replaced by 'ratio' in profile schema v2".to_string(),
            );
        }
        return Err(format!("Unknown parameter: {effect}.{param}"));
    };
    let v = id.range().validate(&format!("{effect}.{param}"), v)?;
    DspParams::set_f32(p.scalar(id), v);
    Ok(())
}

#[tauri::command]
pub fn set_param(
    effect: String,
    param: String,
    value: f64,
    handle: State<'_, EngineHandle>,
) -> Result<(), String> {
    route_param(&handle.dsp_params, &effect, &param, value as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::params::DspParams;

    /// Verify that "makeupGain" (camelCase) routes correctly to the compressor
    /// makeup gain atomic and returns Ok.
    #[test]
    fn set_param_makeup_gain_camel_case_routes_ok() {
        let p = DspParams::new();
        let result = route_param(&p, "compressor", "makeupGain", 10.0);
        assert!(result.is_ok(), "expected Ok but got: {:?}", result);
        // Verify the atomic was actually updated
        let stored = DspParams::get_f32(&p.comp_makeup);
        assert!(
            (stored - 10.0).abs() < 1e-5,
            "expected comp_makeup = 10.0, got {stored}"
        );
    }

    #[test]
    fn start_gate_blocks_on_reboot_pending_before_anything_else() {
        assert_eq!(start_gate(true, Some("mic")), StartGate::BlockedForReboot);
        assert_eq!(start_gate(true, None), StartGate::BlockedForReboot);
    }

    #[test]
    fn engine_tray_state_is_red_when_stopped_and_follows_processing_when_running() {
        assert_eq!(engine_tray_state(false, true), TrayState::Red);
        assert_eq!(engine_tray_state(false, false), TrayState::Red);
        assert_eq!(engine_tray_state(true, true), TrayState::Green);
        assert_eq!(engine_tray_state(true, false), TrayState::Yellow);
    }

    #[test]
    fn start_gate_waits_for_an_input() {
        assert_eq!(start_gate(false, None), StartGate::NoInput);
        assert_eq!(start_gate(false, Some("mic")), StartGate::Proceed("mic"));
    }

    fn handle() -> EngineHandle {
        EngineHandle::new(
            Arc::new(AudioEngineState::new()),
            Arc::new(DspParams::new()),
        )
    }

    #[test]
    fn stopping_a_stopped_engine_is_a_no_op() {
        let h = handle();
        assert!(!h.is_running());
        assert!(h.running_snapshot().is_none());
        assert!(!h.stop_engine_if(None));
        assert!(!h.stop_engine_if(Some(0)));
    }

    #[test]
    fn clearing_a_run_drops_reader_and_running_flag() {
        let h = handle();
        let (_writer, reader) = crate::dsp::spectrum::create_spectrum_pair(48_000);
        let generation = {
            let _engine = h.engine.lock().unwrap();
            h.mark_started_locked(reader)
        };
        assert_eq!(generation, 1);
        assert!(h.is_running());
        assert!(h.spectrum_reader.lock().unwrap().is_some());
        {
            let _engine = h.engine.lock().unwrap();
            h.clear_run_locked();
        }
        assert!(!h.is_running());
        assert!(h.spectrum_reader.lock().unwrap().is_none());
        assert!(h.monitor.lock().unwrap().is_none());
    }

    fn mark_started(h: &EngineHandle) -> u64 {
        let (_writer, reader) = crate::dsp::spectrum::create_spectrum_pair(48_000);
        let _engine = h.engine.lock().unwrap();
        h.mark_started_locked(reader)
    }

    #[test]
    fn stop_for_a_superseded_run_leaves_the_new_run_alone() {
        let h = handle();
        let first = mark_started(&h);
        let second = mark_started(&h);
        assert!(second > first);

        assert!(
            !h.stop_engine_if(Some(first)),
            "an observer of the first run must not stop the second"
        );
        assert!(h.is_running());
        assert!(h.spectrum_reader.lock().unwrap().is_some());

        assert!(h.stop_engine_if(Some(second)));
        assert!(!h.is_running());
        assert!(h.spectrum_reader.lock().unwrap().is_none());
    }

    #[test]
    fn unconditional_stop_clears_the_spectrum_reader() {
        let h = handle();
        mark_started(&h);
        assert!(h.stop_engine_if(None));
        assert!(h.spectrum_reader.lock().unwrap().is_none());
        assert!(!h.stop_engine_if(None), "second stop is a no-op");
    }

    #[test]
    fn every_table_param_routes_and_is_range_checked() {
        use crate::dsp::param_table::SCALAR_PARAMS;
        let p = DspParams::new();
        for d in &SCALAR_PARAMS {
            let atomic = p.scalar(d.param);
            for v in [d.range.min, d.range.max] {
                route_param(&p, d.effect, d.key, v).unwrap();
                assert_eq!(DspParams::get_f32(atomic), v, "{}.{}", d.effect, d.key);
            }
            for bad in [d.range.min - 1.0, d.range.max + 1.0, f32::NAN] {
                assert!(
                    route_param(&p, d.effect, d.key, bad).is_err(),
                    "{}.{} = {bad}",
                    d.effect,
                    d.key
                );
                assert_eq!(
                    DspParams::get_f32(atomic),
                    d.range.max,
                    "a rejected value must not be written"
                );
            }
        }
    }

    #[test]
    fn unknown_names_and_legacy_reduction_are_rejected() {
        let p = DspParams::new();
        assert!(route_param(&p, "reverb", "mix", 0.5)
            .unwrap_err()
            .contains("reverb.mix"));
        assert!(
            route_param(&p, "eq", "gain", 0.0).is_err(),
            "EQ goes through set_eq_band"
        );
        assert!(route_param(&p, "deEsser", "reduction", 6.0)
            .unwrap_err()
            .contains("ratio"));
    }

    fn band(filter_type: FilterType, frequency: f64, gain: f64, q: f64) -> EqBandUpdate {
        EqBandUpdate {
            enabled: true,
            filter_type,
            frequency,
            gain,
            q,
        }
    }

    #[test]
    fn eq_band_update_writes_a_valid_band() {
        let p = DspParams::new();
        let update = EqBandUpdate {
            enabled: false,
            ..band(FilterType::LowShelf, 120.0, -6.0, 0.7)
        };
        route_eq_band(&p, 7, &update).unwrap();
        let b = &p.eq_bands[7];
        assert!(!b.get_enabled());
        assert_eq!(b.get_filter_type(), FilterType::LowShelf);
        assert_eq!(b.get_frequency(), 120.0);
        assert_eq!(b.get_gain(), -6.0);
        assert_eq!(b.get_q(), 0.7);
    }

    #[test]
    fn eq_band_update_rejects_invalid_input_without_writing() {
        let p = DspParams::new();
        let before = p.get_all_params().eq;
        let invalid = [
            band(FilterType::Bell, 1000.0, 30.0, 1.0),
            band(FilterType::Bell, 10.0, 0.0, 1.0),
            band(FilterType::Bell, 1000.0, 0.0, 0.0),
            band(FilterType::Bell, f64::NAN, 0.0, 1.0),
            band(FilterType::BandPass, 1000.0, 0.0, 1.0),
        ];
        for update in &invalid {
            assert!(route_eq_band(&p, 0, update).is_err(), "{update:?}");
        }
        assert!(route_eq_band(&p, 8, &band(FilterType::Bell, 1000.0, 0.0, 1.0)).is_err());
        assert_eq!(p.get_all_params().eq, before);
    }

    /// A hand-edited profile with an out-of-range band must not leave that
    /// band uneditable: the UI resends the whole band on every change, built
    /// from what load returned.
    #[test]
    fn band_loaded_out_of_range_stays_editable() {
        use crate::profile_manager::{AllDspParams, EqBandData};
        let p = DspParams::new();
        let mut stored = AllDspParams::default();
        stored.eq.bands[2] = EqBandData {
            frequency: 25_000.0,
            q: 0.0,
            ..EqBandData::default()
        };
        stored.compressor.ratio = 50.0;

        let loaded = p.apply_profile(&stored);
        let band = &loaded.eq.bands[2];
        assert_eq!((band.frequency, band.q), (20_000.0, 0.1));
        assert_eq!(loaded.compressor.ratio, 20.0);

        // The user then moves only the gain knob.
        let update = EqBandUpdate {
            enabled: band.enabled,
            filter_type: FilterType::Bell,
            frequency: band.frequency.into(),
            gain: 6.0,
            q: band.q.into(),
        };
        route_eq_band(&p, 2, &update).unwrap();
        assert_eq!(p.eq_bands[2].get_gain(), 6.0);
    }

    /// Every filter type the UI offers reaches the band through
    /// `set_eq_band` and comes back under the same name.
    #[test]
    fn every_ui_filter_type_round_trips_through_set_eq_band() {
        let names = [
            "bell",
            "highPass",
            "lowPass",
            "highShelf",
            "lowShelf",
            "highPass48",
            "lowPass48",
        ];
        let p = DspParams::new();
        for (i, name) in names.into_iter().enumerate() {
            let json = format!(
                r#"{{"enabled":true,"filterType":"{name}","frequency":80,"gain":0,"q":0.7}}"#
            );
            let update: EqBandUpdate = serde_json::from_str(&json).unwrap();
            route_eq_band(&p, i, &update).unwrap();
            let readback = serde_json::to_value(&p.get_all_params().eq.bands[i]).unwrap();
            assert_eq!(readback["filterType"], name);
        }
    }

    /// The de-esser's internal band-pass and unknown names never reach a band.
    #[test]
    fn set_eq_band_rejects_unknown_and_internal_filter_types() {
        for name in ["bandPass", "unknown", "bandStop", "HighPass", ""] {
            let json = format!(
                r#"{{"enabled":true,"filterType":"{name}","frequency":80,"gain":0,"q":0.7}}"#
            );
            assert!(
                serde_json::from_str::<EqBandUpdate>(&json).is_err(),
                "{name}"
            );
        }
    }

    /// Verify that snake_case "makeup_gain" is rejected — callers must use camelCase.
    #[test]
    fn set_param_makeup_gain_snake_case_returns_error() {
        let p = DspParams::new();
        let result = route_param(&p, "compressor", "makeup_gain", 10.0);
        assert!(
            result.is_err(),
            "expected Err for snake_case param name but got Ok"
        );
        let msg = result.unwrap_err();
        assert!(
            msg.contains("makeup_gain"),
            "error message should contain the bad param name, got: {msg}"
        );
    }
}

/// Set bypass state for a named effect.
///
/// Writes directly to `DspParams` atomics — no locking, no allocation.
/// Effect names: noiseGate, eq, deEsser, compressor, limiter
#[tauri::command]
pub fn set_bypass(
    effect: String,
    bypassed: bool,
    handle: State<'_, EngineHandle>,
) -> Result<(), String> {
    let p = &handle.dsp_params;
    match effect.as_str() {
        "noiseGate" => p.bypass_gate.store(bypassed, Ordering::Relaxed),
        "eq" => p.bypass_eq.store(bypassed, Ordering::Relaxed),
        "deEsser" => p.bypass_deesser.store(bypassed, Ordering::Relaxed),
        "compressor" => p.bypass_compressor.store(bypassed, Ordering::Relaxed),
        "limiter" => p.bypass_limiter.store(bypassed, Ordering::Relaxed),
        _ => return Err(format!("Unknown effect: {effect}")),
    }
    Ok(())
}

/// One EQ band as `set_eq_band` takes it. An unknown filter type fails the
/// call before anything is written.
#[derive(Debug, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EqBandUpdate {
    pub enabled: bool,
    pub filter_type: FilterType,
    pub frequency: f64,
    pub gain: f64,
    pub q: f64,
}

/// Validate a band update against `param_table` and write it. Like
/// `route_param`, an out-of-range value (or NaN) is rejected and the band is
/// left untouched; nothing is written unless every field is valid.
pub(crate) fn route_eq_band(
    p: &DspParams,
    band_index: usize,
    band: &EqBandUpdate,
) -> Result<(), String> {
    use crate::dsp::param_table::{EQ_BAND_COUNT, EQ_FREQUENCY, EQ_GAIN, EQ_Q};

    let Some(target) = p.eq_bands.get(band_index) else {
        return Err(format!(
            "Invalid band index {band_index}: must be 0–{}",
            EQ_BAND_COUNT - 1
        ));
    };
    let filter_type = band
        .filter_type
        .selectable()
        .ok_or_else(|| format!("Filter type {:?} is internal", band.filter_type))?;
    let frequency = EQ_FREQUENCY.validate("eq.frequency", band.frequency as f32)?;
    let gain = EQ_GAIN.validate("eq.gain", band.gain as f32)?;
    let q = EQ_Q.validate("eq.q", band.q as f32)?;
    target.store(band.enabled, filter_type, frequency, gain, q);
    Ok(())
}

/// Update all parameters for a single EQ band (index 0–7).
#[tauri::command]
pub fn set_eq_band(
    band_index: usize,
    band: EqBandUpdate,
    handle: State<'_, EngineHandle>,
) -> Result<(), String> {
    route_eq_band(&handle.dsp_params, band_index, &band)
}

// ────────────────────────────────────────────────────────────────────────────
// Profile management
// ────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn list_profiles(
    profile_mgr: State<'_, Mutex<ProfileManager>>,
) -> Result<Vec<ProfileSummary>, String> {
    profile_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?
        .list()
}

#[tauri::command]
pub fn save_profile(
    name: String,
    handle: State<'_, EngineHandle>,
    profile_mgr: State<'_, Mutex<ProfileManager>>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<ProfileSummary, String> {
    let params = handle.dsp_params.get_all_params();
    let summary = profile_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?
        .save(&name, params)?;
    log::info!("Profile saved: '{}' (id={})", name, summary.id);

    // Set the newly saved profile as active
    settings_mgr.update(|s| {
        s.active_profile_id = Some(summary.id.clone());
    })?;

    Ok(summary)
}

#[tauri::command]
pub fn load_profile(
    id: String,
    handle: State<'_, EngineHandle>,
    profile_mgr: State<'_, Mutex<ProfileManager>>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<AllDspParams, String> {
    log::info!("Loading profile: {id}");
    let profile = profile_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?
        .load(&id)?;
    // Apply all parameters to the engine atomics; the UI gets the values
    // as loaded (clamped), not as stored.
    let params = handle.dsp_params.apply_profile(&profile.dsp_params());

    // Update active profile in settings
    settings_mgr.update(|s| {
        s.active_profile_id = Some(id);
    })?;

    Ok(params)
}

#[tauri::command]
pub fn update_profile(
    id: String,
    handle: State<'_, EngineHandle>,
    profile_mgr: State<'_, Mutex<ProfileManager>>,
) -> Result<ProfileSummary, String> {
    let params = handle.dsp_params.get_all_params();
    profile_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?
        .update(&id, params)
}

#[tauri::command]
pub fn delete_profile(
    id: String,
    profile_mgr: State<'_, Mutex<ProfileManager>>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<(), String> {
    log::info!("Deleting profile: {id}");
    profile_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?
        .delete(&id)?;

    // If deleted profile was active, clear active profile
    let settings = settings_mgr.get();
    if settings.active_profile_id.as_deref() == Some(&id) {
        settings_mgr.update(|s| {
            s.active_profile_id = None;
        })?;
    }

    Ok(())
}

// ────────────────────────────────────────────────────────────────────────────
// Settings commands
// ────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn get_settings(settings_mgr: State<'_, SettingsManager>) -> AppSettings {
    settings_mgr.get()
}

#[tauri::command]
pub fn set_auto_launch<R: Runtime>(
    enabled: bool,
    app: AppHandle<R>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;

    let autostart = app.autolaunch();
    if enabled {
        autostart
            .enable()
            .map_err(|e| format!("Failed to enable auto-launch: {e}"))?;
    } else {
        autostart
            .disable()
            .map_err(|e| format!("Failed to disable auto-launch: {e}"))?;
    }

    settings_mgr.update(|s| {
        s.auto_launch = enabled;
        // Fresh opt-ins write the current expected args version inline so
        // the migration path doesn't have to fire on the next launch (the
        // plugin already wrote the new args during `enable()` above). When
        // disabling, we still bump the marker — the next `enable()` will
        // pick up whatever the binary's current args are anyway, and a
        // non-zero marker here avoids a spurious migration on the next
        // launch with auto_launch=true.
        s.launch_agent_args_version = crate::EXPECTED_LAUNCH_AGENT_ARGS_VERSION;
    })
}

// ────────────────────────────────────────────────────────────────────────────
// Session restore
// ────────────────────────────────────────────────────────────────────────────

/// Where the saved input device stands at restore time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SavedInput {
    NotSet,
    Available(String),
    /// Saved but not enumerated right now — typically a USB/Bluetooth mic
    /// that has not appeared yet when Klaar autostarts at login.
    Unavailable(String),
}

pub(crate) fn classify_saved_input(
    saved: Option<&str>,
    is_available: impl FnOnce(&str) -> bool,
) -> SavedInput {
    match saved {
        None => SavedInput::NotSet,
        Some(uid) if is_available(uid) => SavedInput::Available(uid.to_string()),
        Some(uid) => SavedInput::Unavailable(uid.to_string()),
    }
}

/// Prefix of the restore warning that logs an engine-start failure.
const ENGINE_START_FAILED_PREFIX: &str = "Failed to start audio engine: ";

/// Pure assembly of the `restore_session` answer.
///
/// `start` is `None` when no start was attempted (no usable saved input),
/// otherwise the result of `try_start_engine`. `settings` must be read after
/// every restore-time settings mutation.
pub(crate) fn finish_restore(
    settings: AppSettings,
    loaded_profile_params: Option<AllDspParams>,
    mut warnings: Vec<String>,
    saved_input: &SavedInput,
    start: Option<Result<bool, EngineError>>,
) -> RestoreSessionResult {
    let input_device_missing = matches!(saved_input, SavedInput::Unavailable(_));
    if let SavedInput::Unavailable(uid) = saved_input {
        warnings.push(format!(
            "Saved input device '{uid}' is not connected; it will be used when it reappears"
        ));
    }
    let (engine_started, engine_start_error) = match start {
        Some(Ok(started)) => (started, None),
        Some(Err(e)) => {
            warnings.push(format!("{ENGINE_START_FAILED_PREFIX}{e}"));
            (false, Some(e))
        }
        None => (false, None),
    };
    RestoreSessionResult {
        settings,
        loaded_profile_params,
        warnings,
        engine_started,
        engine_start_error,
        input_device_missing,
    }
}

/// Called by the frontend on startup to restore the previous session state.
/// Returns the settings as they stand after restore, the loaded profile
/// params, and whether the engine is actually running.
///
/// A saved input that is not enumerated yet is kept in settings rather than
/// erased: at login a USB/Bluetooth mic often appears seconds after Klaar,
/// and the frontend's devices-changed auto-reconnect picks it up then.
#[tauri::command]
pub async fn restore_session<R: Runtime>(
    app: AppHandle<R>,
    handle: State<'_, EngineHandle>,
    profile_mgr: State<'_, Mutex<ProfileManager>>,
    settings_mgr: State<'_, SettingsManager>,
) -> Result<RestoreSessionResult, String> {
    log::info!("Restoring session...");
    let settings = settings_mgr.get();
    let mut warnings = Vec::new();

    // 1. Saved input device.
    let saved_input = classify_saved_input(settings.input_device_id.as_deref(), |uid| {
        device_manager::validate_device_uid(uid, true).is_ok()
    });

    // 2. Load active profile (if set)
    let mut loaded_profile_params = None;
    if let Some(ref profile_id) = settings.active_profile_id {
        match profile_mgr
            .lock()
            .map_err(|e| format!("Lock poisoned: {e}"))?
            .load(profile_id)
        {
            Ok(profile) => {
                loaded_profile_params =
                    Some(handle.dsp_params.apply_profile(&profile.dsp_params()));
            }
            Err(_) => {
                warnings.push(format!(
                    "Saved profile '{}' not found, using defaults",
                    profile_id
                ));
                settings_mgr.update(|s| s.active_profile_id = None).ok();
            }
        }
    }

    // 3. Restore processing state
    handle
        .state
        .processing_enabled
        .store(settings.processing_enabled, Ordering::Relaxed);

    // 4. Start the engine when the saved input is there. A persistent
    //    mic-permission denial surfaces as a structured warning so the
    //    frontend can recognise it and show the Privacy Settings banner.
    let start = match &saved_input {
        SavedInput::Available(uid) => {
            Some(try_start_engine(&app, &handle, Some(uid.clone())).await)
        }
        SavedInput::NotSet | SavedInput::Unavailable(_) => None,
    };

    let result = finish_restore(
        settings_mgr.get(),
        loaded_profile_params,
        warnings,
        &saved_input,
        start,
    );
    for warning in &result.warnings {
        log::warn!("Session restore: {}", warning);
    }
    Ok(result)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RestoreSessionResult {
    pub settings: AppSettings,
    pub loaded_profile_params: Option<AllDspParams>,
    pub warnings: Vec<String>,
    /// Whether the engine is running when restore returns.
    pub engine_started: bool,
    /// Why the attempted engine start failed, if it did.
    pub engine_start_error: Option<EngineError>,
    /// The saved input device is set but not currently connected.
    pub input_device_missing: bool,
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    fn settings_with_input(uid: Option<&str>) -> AppSettings {
        AppSettings {
            input_device_id: uid.map(str::to_string),
            ..AppSettings::default()
        }
    }

    #[test]
    fn classify_saved_input_covers_all_cases() {
        assert_eq!(
            classify_saved_input(None, |_| unreachable!()),
            SavedInput::NotSet
        );
        assert_eq!(
            classify_saved_input(Some("mic"), |_| true),
            SavedInput::Available("mic".into())
        );
        assert_eq!(
            classify_saved_input(Some("mic"), |_| false),
            SavedInput::Unavailable("mic".into())
        );
    }

    #[test]
    fn started_engine_reports_started() {
        let saved = SavedInput::Available("mic".into());
        let r = finish_restore(
            settings_with_input(Some("mic")),
            None,
            vec![],
            &saved,
            Some(Ok(true)),
        );
        assert!(r.engine_started);
        assert!(!r.input_device_missing);
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn deliberately_not_started_is_not_reported_as_started() {
        // try_start_engine returns Ok(false) when a reboot is pending.
        let saved = SavedInput::Available("mic".into());
        let r = finish_restore(
            settings_with_input(Some("mic")),
            None,
            vec![],
            &saved,
            Some(Ok(false)),
        );
        assert!(!r.engine_started);
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn failed_start_is_a_prefixed_warning() {
        let saved = SavedInput::Available("mic".into());
        let r = finish_restore(
            settings_with_input(Some("mic")),
            None,
            vec![],
            &saved,
            Some(Err(EngineError::SampleRateMismatch(
                "44100 vs 48000".into(),
            ))),
        );
        assert!(!r.engine_started);
        assert_eq!(
            r.warnings,
            vec!["Failed to start audio engine: sample_rate_mismatch: 44100 vs 48000".to_string()]
        );
        assert_eq!(
            r.engine_start_error,
            Some(EngineError::SampleRateMismatch("44100 vs 48000".into()))
        );
    }

    #[test]
    fn missing_saved_input_is_kept_and_flagged() {
        let saved = SavedInput::Unavailable("usb-mic".into());
        let r = finish_restore(
            settings_with_input(Some("usb-mic")),
            None,
            vec![],
            &saved,
            None,
        );
        assert!(!r.engine_started);
        assert!(r.input_device_missing);
        assert_eq!(r.settings.input_device_id.as_deref(), Some("usb-mic"));
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains("usb-mic"));
        assert!(!r.warnings[0].starts_with(ENGINE_START_FAILED_PREFIX));
    }

    #[test]
    fn earlier_warnings_are_kept_in_order() {
        let r = finish_restore(
            settings_with_input(None),
            None,
            vec!["profile warning".into()],
            &SavedInput::NotSet,
            None,
        );
        assert_eq!(r.warnings, vec!["profile warning".to_string()]);
        assert!(!r.engine_started);
        assert!(!r.input_device_missing);
    }

    #[test]
    fn result_serialises_with_camel_case_flags() {
        let r = finish_restore(
            settings_with_input(None),
            None,
            vec![],
            &SavedInput::NotSet,
            None,
        );
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["engineStarted"], false);
        assert_eq!(json["inputDeviceMissing"], false);
        assert_eq!(json["engineStartError"], serde_json::Value::Null);

        let saved = SavedInput::Available("mic".into());
        let failed = finish_restore(
            settings_with_input(Some("mic")),
            None,
            vec![],
            &saved,
            Some(Err(EngineError::MicrophonePermissionDeniedPersistent)),
        );
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(
            json["engineStartError"],
            serde_json::json!({ "kind": "microphone_permission_denied_persistent" })
        );
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Record & Playback commands
// ────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn start_recording(
    max_seconds: u32,
    handle: State<'_, EngineHandle>,
    recording_mgr: State<'_, Mutex<RecordingManager>>,
) -> Result<(), String> {
    // Verify engine is running
    if !handle.is_running() {
        return Err("Engine is not running — cannot record".to_string());
    }

    let sample_rate = handle.state.get_sample_rate();

    let mut mgr = recording_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?;

    let buffer = mgr.start_recording(max_seconds, sample_rate)?;

    // Store the buffer in the engine state so the audio callback can access it
    handle.state.set_recording(Some(buffer));

    Ok(())
}

// Writes the WAV file: `async` keeps the disk I/O off the main thread.
#[tauri::command(async)]
pub fn stop_recording(
    handle: State<'_, EngineHandle>,
    recording_mgr: State<'_, Mutex<RecordingManager>>,
) -> Result<String, String> {
    // Clear the recording state from the audio callback first
    handle.state.clear_recording();

    let mut mgr = recording_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?;

    mgr.stop_recording()
}

// Reads and decodes the WAV file: `async` keeps it off the main thread.
#[tauri::command(async)]
pub fn play_recording(
    recording_id: String,
    output_device_uid: String,
    handle: State<'_, EngineHandle>,
    recording_mgr: State<'_, Mutex<RecordingManager>>,
) -> Result<(), String> {
    // The render callback plays the clip; without it nothing would.
    if !handle.is_running() {
        return Err("Engine is not running — cannot play recording".to_string());
    }

    let mut mgr = recording_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?;

    mgr.play_recording(&recording_id, &output_device_uid, &handle.state)
}

#[tauri::command]
pub fn stop_playback(
    handle: State<'_, EngineHandle>,
    recording_mgr: State<'_, Mutex<RecordingManager>>,
) -> Result<(), String> {
    let mut mgr = recording_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?;

    mgr.stop_playback(&handle.state);
    Ok(())
}

/// Whether a recording is still playing. Polled by the frontend while it
/// shows playback as active; releases the playback once the clip has played
/// out or the engine has stopped.
#[tauri::command]
pub fn poll_playback(
    handle: State<'_, EngineHandle>,
    recording_mgr: State<'_, Mutex<RecordingManager>>,
) -> Result<bool, String> {
    let engine_running = handle.is_running();

    let mut mgr = recording_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?;

    Ok(mgr.poll_playback(&handle.state, engine_running))
}

#[tauri::command]
pub fn delete_recording(
    recording_id: String,
    recording_mgr: State<'_, Mutex<RecordingManager>>,
) -> Result<(), String> {
    let mgr = recording_mgr
        .lock()
        .map_err(|e| format!("Lock poisoned: {e}"))?;

    mgr.delete_recording(&recording_id)
}
