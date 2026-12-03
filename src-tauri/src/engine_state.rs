use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use crate::recording_manager::Playback;
use crate::rt::{AudioRing, HandoffSlot};

/// Shared state between the audio thread and the Tauri command handlers.
///
/// The audio thread only ever does atomic loads/stores here: scalar fields
/// are atomics (f32 values stored as bits in `AtomicU32`), and buffers are
/// reached through [`HandoffSlot`]s, whose internal mutex is taken only by
/// the command thread when it swaps a buffer in or out.
pub struct AudioEngineState {
    // ── Control (written by UI, read by audio thread) ──────────────────────
    pub processing_enabled: AtomicBool,

    /// Set when the user has installed/updated the Klaar driver and not
    /// yet rebooted. While true, `try_start_engine` early-returns — see
    /// `commands::start_gate`. Decided only in `commands::system`, which
    /// derives it from `onboarding-state.json` and `kern.boottime`: seeded at
    /// startup, then updated by the `get_reboot_pending` and
    /// `mark_reboot_pending` commands.
    ///
    /// Read by command-thread callers only — never touched by the audio
    /// callback.
    pub reboot_pending: AtomicBool,

    // ── Meters (written by audio thread, read by UI) ────────────────────────
    /// Input peak level as dBFS (stored as f32 bits in AtomicU32)
    pub input_level_peak: AtomicU32,
    /// Output peak level as dBFS
    pub output_level_peak: AtomicU32,
    /// Gate gain reduction in dB (≤ 0), peak of the last block
    pub gate_reduction: AtomicU32,
    /// De-esser gain reduction in dB (≤ 0), peak of the last block
    pub deesser_reduction: AtomicU32,
    /// De-esser sidechain envelope peak in dBFS, range [-96, 0].
    /// Published every buffer regardless of bypass — the user needs to see
    /// what the bandpass detector *would* see before engaging the effect.
    pub deesser_sidechain_db: AtomicU32,
    /// Compressor gain reduction in dB (≤ 0), peak of the last block
    pub comp_reduction: AtomicU32,
    /// Limiter gain reduction in dB (≤ 0), peak of the last block
    pub limiter_reduction: AtomicU32,

    // ── Engine info ─────────────────────────────────────────────────────────
    /// Negotiated sample rate (set when engine starts, read by recording).
    pub sample_rate: AtomicU32,

    // ── Buffers handed to the output render callback ───────────────────────
    /// Recording take. While set, the render callback appends the raw
    /// (pre-chain) mic signal to it.
    recording: HandoffSlot<AudioRing>,
    /// Listen-back clip. While set, the render callback plays it through the
    /// chain to the headphone monitor and sends silence to the virtual mic.
    playback: HandoffSlot<Playback>,
}

impl AudioEngineState {
    pub fn new() -> Self {
        // Initialise all meters to silence floor (-96 dBFS)
        let silence_bits = (-96.0f32).to_bits();
        Self {
            processing_enabled: AtomicBool::new(true),
            reboot_pending: AtomicBool::new(false),
            input_level_peak: AtomicU32::new(silence_bits),
            output_level_peak: AtomicU32::new(silence_bits),
            gate_reduction: AtomicU32::new(0.0f32.to_bits()),
            deesser_reduction: AtomicU32::new(0.0f32.to_bits()),
            deesser_sidechain_db: AtomicU32::new(silence_bits),
            comp_reduction: AtomicU32::new(0.0f32.to_bits()),
            limiter_reduction: AtomicU32::new(0.0f32.to_bits()),
            sample_rate: AtomicU32::new(48000),
            recording: HandoffSlot::new(),
            playback: HandoffSlot::new(),
        }
    }

    // ── Convenience helpers for f32 ─────────────────────────────────────────

    pub fn set_input_peak(&self, db: f32) {
        self.input_level_peak.store(db.to_bits(), Ordering::Relaxed);
    }

    pub fn set_output_peak(&self, db: f32) {
        self.output_level_peak
            .store(db.to_bits(), Ordering::Relaxed);
    }

    /// Store the negotiated sample rate (called when the engine starts).
    pub fn set_sample_rate(&self, rate: u32) {
        self.sample_rate.store(rate, Ordering::Relaxed);
    }

    /// Read the current sample rate.
    pub fn get_sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }

    // ── Reboot-pending gate ─────────────────────────────────────────────────

    /// Set/clear the post-install reboot-pending flag. Toggled from the
    /// command thread only — see field-level docs.
    #[inline]
    pub fn set_reboot_pending(&self, pending: bool) {
        self.reboot_pending.store(pending, Ordering::Relaxed);
    }

    /// True when the audio engine must NOT start because the user has
    /// installed/updated the driver and not yet rebooted.
    #[inline]
    pub fn is_reboot_pending(&self) -> bool {
        self.reboot_pending.load(Ordering::Relaxed)
    }

    // ── Recording / playback handoff ───────────────────────────────────────
    //
    // The setters and clearers are for command threads only; each returns
    // once the render callback can no longer see the previous buffer.

    /// Start feeding the raw mic into `buffer`.
    pub fn set_recording(&self, buffer: Option<Arc<AudioRing>>) {
        self.recording.replace(buffer);
    }

    /// Stop feeding the recording buffer. Once this returns, the caller's
    /// `Arc` is the only user of the buffer, so it can be drained safely.
    pub fn clear_recording(&self) {
        self.recording.replace(None);
    }

    /// Start playing `playback` in place of the live mic.
    pub fn set_playback(&self, playback: Arc<Playback>) {
        self.playback.replace(Some(playback));
    }

    /// Return the render callback to the live mic.
    pub fn clear_playback(&self) {
        self.playback.replace(None);
    }

    /// Whether a playback clip is currently handed to the render callback.
    pub fn is_playback_set(&self) -> bool {
        self.playback.is_set()
    }

    /// Render callback: run `f` on the active recording buffer, if any.
    #[inline]
    pub fn with_recording<R>(&self, f: impl FnOnce(&AudioRing) -> R) -> Option<R> {
        self.recording.with(f)
    }

    /// Render callback: run `f` on the active playback, if any.
    #[inline]
    pub fn with_playback<R>(&self, f: impl FnOnce(&Playback) -> R) -> Option<R> {
        self.playback.with(f)
    }
}

impl Default for AudioEngineState {
    fn default() -> Self {
        Self::new()
    }
}

/// Data transfer object for the `get_meters` IPC command.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MeterData {
    /// Input peak in dBFS (range: -96 .. 0)
    pub input_level: f32,
    /// Output peak in dBFS (range: -96 .. 0)
    pub output_level: f32,
    /// Gate gain reduction in dB (≤ 0), peak of the last block
    pub gate_reduction: f32,
    /// De-esser gain reduction in dB (≤ 0), peak of the last block
    pub de_esser_reduction: f32,
    /// De-esser sidechain envelope peak in dBFS, range [-96, 0], peak of the
    /// last block. Published every block, even while the de-esser is
    /// bypassed. The frontend smooths it like the input and output levels,
    /// and the de-esser panel draws it against a -60 dB floor, because
    /// speech reads between about -10 and -50 dBFS.
    pub de_esser_sidechain_db: f32,
    /// Compressor gain reduction in dB (≤ 0), peak of the last block
    pub compressor_reduction: f32,
    /// Limiter gain reduction in dB (≤ 0), peak of the last block
    pub limiter_reduction: f32,
}
