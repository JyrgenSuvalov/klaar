/// Klaar Audio Engine — CoreAudio with DSP chain processing.
///
/// Architecture:
///   - Two AUHAL AudioUnits: one input, one output (pattern from coreaudio-rs examples)
///   - Input AudioUnit's `set_input_callback`: reads mic samples → lock-free ring
///   - Output AudioUnit's `set_render_callback`: drains ring → [`OutputRenderer`]
///     (recording tap → ProcessorChain → mute) → output
///   - Meter values written to AtomicU32 (f32 bits) on the audio thread
///   - ProcessorChain: NoiseGate → ParametricEQ → DeEsser → Compressor → Limiter
///
/// Real-time rules (callbacks): NO allocations, NO mutexes, NO log!, NO syscalls.
use coreaudio::audio_unit::audio_format::LinearPcmFlags;
use coreaudio::audio_unit::macos_helpers::audio_unit_from_device_id;
use coreaudio::audio_unit::render_callback::{self, data};
use coreaudio::audio_unit::{Element, SampleFormat, Scope, StreamFormat};
use coreaudio::sys::kAudioUnitProperty_StreamFormat;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::device_manager::{get_device_id_by_uid, get_device_sample_rate_by_uid};
use crate::engine_state::AudioEngineState;
use crate::dsp::mute::MuteStage;
use crate::dsp::{DspParams, ProcessorChain};
use crate::dsp::spectrum::{create_spectrum_pair, SpectrumReader};
use crate::rt::AudioRing;

// ────────────────────────────────────────────────────────────────────────────
// Constants
// ────────────────────────────────────────────────────────────────────────────

/// dBFS floor (used for silence and metering floor)
const METER_FLOOR_DB: f32 = -96.0;
/// Linear amplitude at the meter floor
const METER_FLOOR_LINEAR: f32 = 1.584_893e-5_f32; // 10^(-96/20)

// ────────────────────────────────────────────────────────────────────────────
// AudioEngine
// ────────────────────────────────────────────────────────────────────────────

/// Holds two CoreAudio AudioUnits (input + output) with full DSP chain processing.
///
/// `start()` opens both units; `stop()` tears them down cleanly.
/// Dropping a running engine calls `stop()` automatically.
pub struct AudioEngine {
    /// Input AudioUnit (HAHAL, input enabled)
    input_unit: Option<coreaudio::audio_unit::AudioUnit>,
    /// Output AudioUnit (HAL, output enabled)
    output_unit: Option<coreaudio::audio_unit::AudioUnit>,
    state: Arc<AudioEngineState>,
    dsp_params: Arc<DspParams>,
    pub input_device_uid: Option<String>,
    pub output_device_uid: Option<String>,
}

impl AudioEngine {
    pub fn new(state: Arc<AudioEngineState>, dsp_params: Arc<DspParams>) -> Self {
        Self {
            input_unit: None,
            output_unit: None,
            state,
            dsp_params,
            input_device_uid: None,
            output_device_uid: None,
        }
    }

    /// Start passthrough between `input_uid` and `output_uid`.
    ///
    /// Returns a descriptive `Err` string on failure; the error is forwarded to the frontend.
    pub fn start(&mut self, input_uid: &str, output_uid: &str) -> Result<SpectrumReader, String> {
        // Always stop cleanly before (re-)starting
        self.stop();

        // ── Sample rate check ──────────────────────────────────────────────
        let input_sr = get_device_sample_rate_by_uid(input_uid)?;
        let output_sr = get_device_sample_rate_by_uid(output_uid)?;

        if (input_sr - output_sr).abs() > 0.5 {
            return Err(format!(
                "sample_rate_mismatch: input {input_sr:.0} Hz ≠ output {output_sr:.0} Hz. \
                 Set both devices to the same sample rate in Audio MIDI Setup.",
            ));
        }
        let sample_rate = input_sr;

        // ── Device IDs ────────────────────────────────────────────────────
        let input_id = get_device_id_by_uid(input_uid)?;
        let output_id = get_device_id_by_uid(output_uid)?;

        // ── Stream format: mono f32 non-interleaved ────────────────────────
        let stream_format = StreamFormat {
            sample_rate,
            sample_format: SampleFormat::F32,
            flags: LinearPcmFlags::IS_FLOAT
                | LinearPcmFlags::IS_PACKED
                | LinearPcmFlags::IS_NON_INTERLEAVED,
            channels: 1,
        };

        // ── Input AudioUnit ────────────────────────────────────────────────
        let mut input_au = audio_unit_from_device_id(input_id, true).map_err(|e| {
            // -66748 (kAudioHardwareNotRunningError) often means mic permission denied
            let s = e.to_string();
            if s.contains("66748") || s.contains("10863") {
                "microphone_permission_denied".to_string()
            } else {
                format!("Failed to open input device: {e}")
            }
        })?;

        let asbd = stream_format.to_asbd();
        input_au
            .set_property(
                kAudioUnitProperty_StreamFormat,
                Scope::Output,
                Element::Input,
                Some(&asbd),
            )
            .map_err(|e| format!("set input stream format: {e}"))?;

        // ── Output AudioUnit ───────────────────────────────────────────────
        let mut output_au =
            audio_unit_from_device_id(output_id, false).map_err(|e| {
                format!("Failed to open output device: {e}")
            })?;

        let asbd = stream_format.to_asbd();
        output_au
            .set_property(
                kAudioUnitProperty_StreamFormat,
                Scope::Input,
                Element::Output,
                Some(&asbd),
            )
            .map_err(|e| format!("set output stream format: {e}"))?;

        // ── Lock-free ring buffer (SPSC) ───────────────────────────────────
        // Sized for ~170 ms at 48 kHz to absorb any callback jitter
        let ring = Arc::new(AudioRing::new(8192));
        let ring_in = ring.clone();

        let state_in = self.state.clone();

        // Build the DSP chain — owned exclusively by the output render callback.
        // The chain reads parameters from Arc<DspParams> (bypass + effect params).
        // No mutex needed: all communication is via atomics.
        let mut chain = ProcessorChain::new(self.dsp_params.clone(), sample_rate as f32);

        // Create spectrum analyzer pair — writer goes into ProcessorChain (post-gate, pre-EQ),
        // reader is returned to the caller for IPC access.
        let (spectrum_writer, spectrum_reader) = create_spectrum_pair(sample_rate as u32);
        chain.set_spectrum_writer(spectrum_writer);

        let mut renderer = OutputRenderer::new(
            self.state.clone(),
            ring,
            chain,
            MuteStage::new(self.dsp_params.clone(), sample_rate as f32),
            sample_rate as f32,
        );

        // ── Register input callback ────────────────────────────────────────
        type InputArgs = render_callback::Args<data::NonInterleaved<f32>>;

        input_au
            .set_input_callback(move |args: InputArgs| {
                let num_frames = args.num_frames;
                let mut data = args.data;

                if let Some(channel) = data.channels_mut().next() {
                    let samples = &channel[..num_frames];
                    // Compute input peak (dBFS) and write to atomic
                    let peak = peak_linear(samples);
                    state_in.set_input_peak(linear_to_db(peak));
                    // Feed ring
                    ring_in.push(samples);
                }
                Ok(())
            })
            .map_err(|e| format!("set_input_callback: {e}"))?;

        // ── Register output render callback ───────────────────────────────
        type OutputArgs = render_callback::Args<data::NonInterleaved<f32>>;

        output_au
            .set_render_callback(move |args: OutputArgs| {
                let num_frames = args.num_frames;
                let mut data = args.data;
                let mut channels = data.channels_mut();

                if let Some(first) = channels.next() {
                    let first = &mut first[..num_frames];
                    renderer.render(first);
                    // The stream format is mono; mirror defensively if the
                    // device ever hands us more channels.
                    for channel in channels {
                        channel[..num_frames].copy_from_slice(first);
                    }
                }

                Ok(())
            })
            .map_err(|e| format!("set_render_callback: {e}"))?;

        // ── Initialize & start both units ─────────────────────────────────
        input_au
            .initialize()
            .map_err(|e| format!("initialize input AudioUnit: {e}"))?;
        output_au
            .initialize()
            .map_err(|e| format!("initialize output AudioUnit: {e}"))?;

        input_au.start().map_err(|e| {
            let s = e.to_string();
            if s.contains("66748") || s.contains("10863") {
                "microphone_permission_denied".to_string()
            } else {
                format!("start input AudioUnit: {e}")
            }
        })?;
        output_au
            .start()
            .map_err(|e| format!("start output AudioUnit: {e}"))?;

        self.input_unit = Some(input_au);
        self.output_unit = Some(output_au);
        self.input_device_uid = Some(input_uid.to_string());
        self.output_device_uid = Some(output_uid.to_string());

        // Store the negotiated sample rate so recording can use it
        self.state.set_sample_rate(sample_rate as u32);

        log::info!(
            "AudioEngine started: {} → {} @ {sample_rate:.0} Hz",
            input_uid,
            output_uid,
        );

        Ok(spectrum_reader)
    }

    /// Stop the AudioUnits and reset meter values to silence.
    pub fn stop(&mut self) {
        if let Some(mut au) = self.input_unit.take() {
            let _ = au.stop();
        }
        if let Some(mut au) = self.output_unit.take() {
            let _ = au.stop();
        }

        // Nothing renders a clip once the units are stopped; withdraw it so
        // the recording manager notices playback has ended.
        self.state.clear_playback();

        // Reset meters to floor
        self.state.set_input_peak(METER_FLOOR_DB);
        self.state.set_output_peak(METER_FLOOR_DB);

        if self.input_device_uid.is_some() {
            log::info!("AudioEngine stopped");
        }
        self.input_device_uid = None;
        self.output_device_uid = None;
    }

    pub fn is_running(&self) -> bool {
        self.input_unit.is_some()
    }

    /// Sample rate the engine was started with (Hz), or `None` if stopped.
    ///
    /// Returns the value stored in `AudioEngineState` by `start()` after
    /// successful AUHAL negotiation, suitable for comparison against a freshly
    /// queried `get_device_sample_rate_by_uid` to detect mid-stream SR drift
    /// (used by `device_format_listener` to decide whether to restart).
    pub fn current_sample_rate(&self) -> Option<u32> {
        if self.is_running() {
            Some(self.state.get_sample_rate())
        } else {
            None
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

// ────────────────────────────────────────────────────────────────────────────
// DSP helpers — allocation-free, called on audio thread
// ────────────────────────────────────────────────────────────────────────────

/// Peak absolute sample value in a buffer.
#[inline(always)]
fn peak_linear(buf: &[f32]) -> f32 {
    buf.iter().fold(0.0f32, |acc, &s| {
        // Flush denormals to zero; guard against NaN/Inf
        let s = if s.is_finite() { s } else { 0.0 };
        acc.max(s.abs())
    })
}

/// Linear amplitude [0..1] → dBFS, clamped to floor.
#[inline(always)]
fn linear_to_db(linear: f32) -> f32 {
    if linear <= METER_FLOOR_LINEAR {
        METER_FLOOR_DB
    } else {
        (20.0 * linear.log10()).max(METER_FLOOR_DB)
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Output render path
// ────────────────────────────────────────────────────────────────────────────

/// Everything the output render callback owns, kept apart from the CoreAudio
/// closure so the signal routing can be tested without devices.
///
/// Per block:
/// 1. Pull the live mic from the input ring (silence on underrun).
/// 2. If recording, append that raw mic block to the take.
/// 3. If a listen-back clip is playing, run the clip (not the mic) through
///    the chain and send it to the headphone monitor; the virtual mic gets
///    silence. Otherwise run the mic through the chain (when processing is
///    on) and the mute stage, and send it to the virtual mic.
pub(crate) struct OutputRenderer {
    state: Arc<AudioEngineState>,
    mic: Arc<AudioRing>,
    chain: ProcessorChain,
    mute: MuteStage,
    sample_rate: f32,
}

impl OutputRenderer {
    pub(crate) fn new(
        state: Arc<AudioEngineState>,
        mic: Arc<AudioRing>,
        chain: ProcessorChain,
        mute: MuteStage,
        sample_rate: f32,
    ) -> Self {
        Self { state, mic, chain, mute, sample_rate }
    }

    /// Fill `out` with the next block for the virtual mic. Real-time safe.
    #[inline]
    pub(crate) fn render(&mut self, out: &mut [f32]) {
        let Self { state, mic, chain, mute, sample_rate } = self;
        let sr = *sample_rate;
        let processing = state.processing_enabled.load(Ordering::Relaxed);

        // The mic is drained even during playback so it doesn't build up a
        // stale backlog to replay afterwards.
        let got = mic.pop(out);
        out[got..].fill(0.0);

        // Record the raw mic: a take can then be auditioned against any
        // settings, and is never processed twice on playback.
        state.with_recording(|take| take.push(out));

        let played_clip = state
            .with_playback(|playback| {
                if !playback.next_block(out) {
                    return false;
                }
                run_chain(chain, state, out, processing, sr);
                playback.monitor().push(out);
                true
            })
            .unwrap_or(false);

        if played_clip {
            // Meter what the user is listening to, then keep the clip off
            // the call.
            state.set_output_peak(linear_to_db(peak_linear(out)));
            out.fill(0.0);
        } else {
            run_chain(chain, state, out, processing, sr);
            // Mute holds whether or not processing is on.
            mute.process(out, sr);
            state.set_output_peak(linear_to_db(peak_linear(out)));
        }
    }
}

/// Run `buf` through the chain when processing is on and publish its
/// gain-reduction meters; otherwise leave `buf` alone and rest the meters.
#[inline]
fn run_chain(
    chain: &mut ProcessorChain,
    state: &AudioEngineState,
    buf: &mut [f32],
    processing: bool,
    sr: f32,
) {
    if processing {
        chain.process(buf, sr);
        state.gate_reduction.store(chain.noise_gate.last_gain_reduction_db.to_bits(), Ordering::Relaxed);
        state.deesser_reduction.store(chain.deesser.last_gain_reduction_db.to_bits(), Ordering::Relaxed);
        state.deesser_sidechain_db.store(chain.deesser.last_sidechain_db.to_bits(), Ordering::Relaxed);
        state.comp_reduction.store(chain.compressor.last_gain_reduction_db.to_bits(), Ordering::Relaxed);
        state.limiter_reduction.store(chain.limiter.last_gain_reduction_db.to_bits(), Ordering::Relaxed);
    } else {
        // Passthrough: zero out meters. Sidechain meter sits at the silence
        // floor since the chain didn't run.
        state.gate_reduction.store(0.0f32.to_bits(), Ordering::Relaxed);
        state.deesser_reduction.store(0.0f32.to_bits(), Ordering::Relaxed);
        state.deesser_sidechain_db.store(METER_FLOOR_DB.to_bits(), Ordering::Relaxed);
        state.comp_reduction.store(0.0f32.to_bits(), Ordering::Relaxed);
        state.limiter_reduction.store(0.0f32.to_bits(), Ordering::Relaxed);
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_manager::Playback;
    use approx::assert_relative_eq;

    // ── OutputRenderer ───────────────────────────────────────────────────────

    const SR: f32 = 48_000.0;
    const BLOCK: usize = 256;

    struct Rig {
        state: Arc<AudioEngineState>,
        params: Arc<DspParams>,
        mic: Arc<AudioRing>,
        renderer: OutputRenderer,
    }

    impl Rig {
        fn new(processing: bool) -> Self {
            let state = Arc::new(AudioEngineState::new());
            state.processing_enabled.store(processing, Ordering::Relaxed);
            let params = Arc::new(DspParams::new());
            let mic = Arc::new(AudioRing::new(8192));
            let renderer = OutputRenderer::new(
                state.clone(),
                mic.clone(),
                ProcessorChain::new(params.clone(), SR),
                MuteStage::new(params.clone(), SR),
                SR,
            );
            Self { state, params, mic, renderer }
        }

        /// Feed one mic block and render one output block of the same size.
        fn render(&mut self, mic_block: &[f32]) -> Vec<f32> {
            self.mic.push(mic_block);
            let mut out = vec![f32::NAN; mic_block.len()];
            self.renderer.render(&mut out);
            out
        }

        /// A chain setting that audibly changes a hot signal.
        fn make_chain_audible(&self) {
            DspParams::set_f32(&self.params.limiter_ceiling, -12.0);
        }
    }

    fn sine(len: usize, amp: f32) -> Vec<f32> {
        (0..len)
            .map(|i| (i as f32 * 1_000.0 / SR * std::f32::consts::TAU).sin() * amp)
            .collect()
    }

    fn drain(ring: &AudioRing) -> Vec<f32> {
        let mut v = vec![0.0; ring.len()];
        let n = ring.pop(&mut v);
        v.truncate(n);
        v
    }

    #[test]
    fn bypassed_unmuted_output_is_the_mic() {
        let mut rig = Rig::new(false);
        let input = sine(BLOCK, 0.5);
        assert_eq!(rig.render(&input), input);
    }

    #[test]
    fn mic_underrun_is_silence() {
        let mut rig = Rig::new(false);
        let mut out = vec![f32::NAN; BLOCK];
        rig.renderer.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
    }

    fn assert_mute_silences_output(processing: bool) {
        let mut rig = Rig::new(processing);
        rig.params.set_muted(true);
        // 50 ms is far past the 2 ms mute-on ramp.
        let mut out = Vec::new();
        for _ in 0..10 {
            out = rig.render(&vec![0.5; BLOCK]);
        }
        assert!(out.iter().all(|&s| s == 0.0), "muted output not silent: {:?}", &out[..4]);
    }

    #[test]
    fn mute_silences_output_with_processing_bypassed() {
        assert_mute_silences_output(false);
    }

    #[test]
    fn mute_silences_output_with_processing_enabled() {
        assert_mute_silences_output(true);
    }

    #[test]
    fn recording_captures_the_raw_mic_not_the_processed_signal() {
        let mut rig = Rig::new(true);
        rig.make_chain_audible();
        let take = Arc::new(AudioRing::new(BLOCK * 4));
        rig.state.set_recording(Some(take.clone()));

        let input = sine(BLOCK * 2, 0.9);
        let mut output = Vec::new();
        for block in input.chunks(BLOCK) {
            output.extend(rig.render(block));
        }
        rig.state.clear_recording();

        assert_ne!(output, input, "chain should have changed the live signal");
        assert_eq!(drain(&take), input);
    }

    #[test]
    fn playback_goes_to_the_monitor_and_the_virtual_mic_gets_silence() {
        let mut rig = Rig::new(false);
        let clip = sine(BLOCK, 0.7);
        let playback = Arc::new(Playback::new(&clip));
        rig.state.set_playback(playback.clone());

        let out = rig.render(&vec![0.3; BLOCK]);

        assert!(out.iter().all(|&s| s == 0.0), "clip or mic leaked to the virtual mic");
        assert_eq!(drain(playback.monitor()), clip);
    }

    #[test]
    fn playback_is_processed_exactly_once() {
        let mut rig = Rig::new(true);
        rig.make_chain_audible();
        let clip = sine(BLOCK * 4, 0.9);
        let playback = Arc::new(Playback::new(&clip));
        rig.state.set_playback(playback.clone());

        for _ in 0..4 {
            rig.render(&vec![0.0; BLOCK]);
        }

        // The same clip through one fresh chain, block by block.
        let mut reference = ProcessorChain::new(rig.params.clone(), SR);
        let mut expected = clip.clone();
        for block in expected.chunks_mut(BLOCK) {
            reference.process(block, SR);
        }
        assert_ne!(expected, clip, "chain should have changed the clip");
        assert_eq!(drain(playback.monitor()), expected);
    }

    #[test]
    fn mute_does_not_silence_listen_back() {
        let mut rig = Rig::new(false);
        rig.params.set_muted(true);
        let clip = vec![0.25; BLOCK];
        let playback = Arc::new(Playback::new(&clip));
        rig.state.set_playback(playback.clone());

        rig.render(&vec![0.0; BLOCK]);
        assert_eq!(drain(playback.monitor()), clip);
    }

    #[test]
    fn live_mic_resumes_when_the_clip_ends_without_a_backlog() {
        let mut rig = Rig::new(false);
        let playback = Arc::new(Playback::new(&vec![0.7; BLOCK + BLOCK / 2]));
        rig.state.set_playback(playback.clone());

        for _ in 0..2 {
            let out = rig.render(&vec![0.1; BLOCK]);
            assert!(out.iter().all(|&s| s == 0.0));
            assert!(rig.mic.is_empty(), "mic must be drained during playback");
        }

        let live = sine(BLOCK, 0.4);
        assert_eq!(rig.render(&live), live, "live mic back once the clip is exhausted");
        drain(playback.monitor());
        assert!(playback.is_finished());
    }

    #[test]
    fn recording_during_playback_records_the_mic_not_the_clip() {
        let mut rig = Rig::new(false);
        rig.state.set_playback(Arc::new(Playback::new(&vec![0.7; BLOCK])));
        let take = Arc::new(AudioRing::new(BLOCK));
        rig.state.set_recording(Some(take.clone()));

        let mic = sine(BLOCK, 0.2);
        rig.render(&mic);
        rig.state.clear_recording();

        assert_eq!(drain(&take), mic);
    }

    // ── linear_to_db ─────────────────────────────────────────────────────────

    #[test]
    fn db_unity_gain_is_zero() {
        assert_relative_eq!(linear_to_db(1.0), 0.0, epsilon = 1e-4);
    }

    #[test]
    fn db_silence_is_floor() {
        assert_relative_eq!(linear_to_db(0.0), METER_FLOOR_DB, epsilon = 1e-4);
    }

    #[test]
    fn db_half_amplitude_is_minus_six() {
        // 20 * log10(0.5) ≈ -6.0206 dBFS
        assert_relative_eq!(linear_to_db(0.5), -6.0206, epsilon = 1e-3);
    }

    #[test]
    fn db_below_floor_is_clamped() {
        // A very small value that would compute far below the floor
        let result = linear_to_db(1e-10);
        assert_relative_eq!(result, METER_FLOOR_DB, epsilon = 1e-4);
    }

}
