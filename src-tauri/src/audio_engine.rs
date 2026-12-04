/// Klaar Audio Engine — CoreAudio with DSP chain processing.
///
/// Architecture:
///   - Two AUHAL AudioUnits: one input, one output (pattern from coreaudio-rs examples)
///   - Input AudioUnit's `set_input_callback`: reads mic samples → [`ClockBridge`]
///   - Output AudioUnit's `set_render_callback`: [`DriftReader`] (holds the
///     bridge at a steady latency across the two clocks) → [`OutputRenderer`]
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
use crate::dsp::mute::{GainRamp, MuteStage};
use crate::dsp::spectrum::{create_spectrum_pair, SpectrumReader};
use crate::dsp::{DspParams, ProcessorChain};
use crate::engine_error::EngineError;
use crate::engine_state::AudioEngineState;
use crate::recording_manager::ClipBlock;
use crate::rt::{ClockBridge, DriftReader, BRIDGE_CAPACITY};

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
    /// The mic → output bridge of the running engine, kept for its
    /// diagnostics.
    mic_bridge: Option<Arc<ClockBridge>>,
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
            mic_bridge: None,
            state,
            dsp_params,
            input_device_uid: None,
            output_device_uid: None,
        }
    }

    /// Start passthrough between `input_uid` and `output_uid`.
    ///
    /// Returns a typed `Err` on failure; the error is forwarded to the frontend.
    pub fn start(
        &mut self,
        input_uid: &str,
        output_uid: &str,
    ) -> Result<SpectrumReader, EngineError> {
        // Always stop cleanly before (re-)starting
        self.stop();

        // ── Sample rate check ──────────────────────────────────────────────
        let input_sr = get_device_sample_rate_by_uid(input_uid)?;
        let output_sr = get_device_sample_rate_by_uid(output_uid)?;

        if (input_sr - output_sr).abs() > 0.5 {
            return Err(EngineError::SampleRateMismatch(format!(
                "input {input_sr:.0} Hz ≠ output {output_sr:.0} Hz. \
                 Set both devices to the same sample rate in Audio MIDI Setup.",
            )));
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
                EngineError::MicrophonePermissionDenied
            } else {
                EngineError::Generic(format!("Failed to open input device: {e}"))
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
        let mut output_au = audio_unit_from_device_id(output_id, false)
            .map_err(|e| format!("Failed to open output device: {e}"))?;

        let asbd = stream_format.to_asbd();
        output_au
            .set_property(
                kAudioUnitProperty_StreamFormat,
                Scope::Input,
                Element::Output,
                Some(&asbd),
            )
            .map_err(|e| format!("set output stream format: {e}"))?;

        // ── Mic → output bridge across the two device clocks ──────────────
        let bridge = Arc::new(ClockBridge::new(BRIDGE_CAPACITY));
        let mut mic = DriftReader::new(bridge.clone(), sample_rate as f32);
        let bridge_in = bridge.clone();

        let state_in = self.state.clone();

        // Build the DSP chain — owned exclusively by the output render callback.
        // The chain reads parameters from Arc<DspParams> (bypass + effect params).
        // No mutex needed: all communication is via atomics.
        let mut chain = ProcessorChain::new(self.dsp_params.clone());

        // Create spectrum analyzer pair — writer goes into ProcessorChain (post-gate, pre-EQ),
        // reader is returned to the caller for IPC access.
        let (spectrum_writer, spectrum_reader) = create_spectrum_pair(sample_rate as u32);
        chain.set_spectrum_writer(spectrum_writer);

        let mut renderer = OutputRenderer::new(
            self.state.clone(),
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
                    bridge_in.push(samples);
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
                    renderer.render_from(&mut mic, first);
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
                EngineError::MicrophonePermissionDenied
            } else {
                EngineError::Generic(format!("start input AudioUnit: {e}"))
            }
        })?;
        output_au
            .start()
            .map_err(|e| format!("start output AudioUnit: {e}"))?;

        self.input_unit = Some(input_au);
        self.output_unit = Some(output_au);
        self.mic_bridge = Some(bridge);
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

        if let Some(bridge) = self.mic_bridge.take() {
            let s = bridge.stats();
            log::info!(
                "AudioEngine stopped (mic clock drift: {} dropped, {} duplicated, \
                 {} underrun samples, {} realigns)",
                s.dropped,
                s.duplicated,
                s.underrun_samples,
                s.realigns,
            );
        } else if self.input_device_uid.is_some() {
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
/// Per block, starting from the live mic block in `out`:
/// 1. If recording, append that mic block (as delivered to the chain) to
///    the take.
/// 2. If a listen-back clip is pending, fade the virtual mic out; once it is
///    silent, run the clip (not the mic) through the chain and send it to
///    the headphone monitor whenever the monitor has room, keeping the
///    virtual mic silent. Otherwise run the mic through the chain (when
///    processing is on) and the mute stage, fading back in after a clip, and
///    send it to the virtual mic.
pub(crate) struct OutputRenderer {
    state: Arc<AudioEngineState>,
    chain: ProcessorChain,
    mute: MuteStage,
    /// Fades the virtual mic out before a clip and back in after it, so the
    /// call hears no click at either end.
    listen_back_fade: GainRamp,
    sample_rate: f32,
}

impl OutputRenderer {
    pub(crate) fn new(
        state: Arc<AudioEngineState>,
        chain: ProcessorChain,
        mute: MuteStage,
        sample_rate: f32,
    ) -> Self {
        Self {
            state,
            chain,
            mute,
            listen_back_fade: GainRamp::new(sample_rate),
            sample_rate,
        }
    }

    /// Read the next mic block from `mic` into `out` and render it. The mic
    /// is read on every block, listen-back included, so it never builds up
    /// a stale backlog to replay afterwards. Real-time safe.
    #[inline]
    pub(crate) fn render_from(&mut self, mic: &mut DriftReader, out: &mut [f32]) {
        mic.read(out);
        self.render(out);
    }

    /// Turn the mic block in `out` into the next block for the virtual mic.
    /// Real-time safe.
    #[inline]
    pub(crate) fn render(&mut self, out: &mut [f32]) {
        let Self {
            state,
            chain,
            mute,
            listen_back_fade: fade,
            sample_rate,
        } = self;
        let sr = *sample_rate;
        let processing = state.processing_enabled.load(Ordering::Relaxed);

        // Record the mic as delivered to the chain, before any processing:
        // a take can then be auditioned against any settings, and is never
        // processed twice on playback.
        state.with_recording(|take| take.push(out));

        // The clip may only start once the virtual mic has faded out: until
        // then `out` still carries the live signal being faded.
        let clip = state.with_playback(|playback| {
            let block = playback.next_block(out, fade.is_silent());
            if block == ClipBlock::Played {
                run_chain(chain, state, out, processing, sr);
                playback.monitor().push(out);
            }
            block
        });

        match clip {
            Some(ClipBlock::Played) => {
                // Meter what the user is listening to, then keep the clip
                // off the call.
                state.set_output_peak(linear_to_db(peak_linear(out)));
                out.fill(0.0);
            }
            Some(ClipBlock::Waiting) if fade.is_silent() => {
                // Headphones are behind; hold the clip and the call silent.
                out.fill(0.0);
            }
            Some(ClipBlock::Waiting) => {
                render_live(chain, mute, fade, state, out, processing, sr, 0.0)
            }
            None => render_live(chain, mute, fade, state, out, processing, sr, 1.0),
        }
    }
}

/// The live-mic path: chain (when processing is on), then mute, then the
/// listen-back fade toward `fade_target`, then the output meter.
#[allow(clippy::too_many_arguments)]
#[inline]
fn render_live(
    chain: &mut ProcessorChain,
    mute: &mut MuteStage,
    fade: &mut GainRamp,
    state: &AudioEngineState,
    out: &mut [f32],
    processing: bool,
    sr: f32,
    fade_target: f32,
) {
    run_chain(chain, state, out, processing, sr);
    // Mute holds whether or not processing is on.
    mute.process(out, sr);
    fade.process(out, sr, fade_target);
    state.set_output_peak(linear_to_db(peak_linear(out)));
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
        state.gate_reduction.store(
            chain.noise_gate.last_gain_reduction_db.to_bits(),
            Ordering::Relaxed,
        );
        state.deesser_reduction.store(
            chain.deesser.last_gain_reduction_db.to_bits(),
            Ordering::Relaxed,
        );
        state
            .deesser_sidechain_db
            .store(chain.deesser.last_sidechain_db.to_bits(), Ordering::Relaxed);
        state.comp_reduction.store(
            chain.compressor.last_gain_reduction_db.to_bits(),
            Ordering::Relaxed,
        );
        state.limiter_reduction.store(
            chain.limiter.last_gain_reduction_db.to_bits(),
            Ordering::Relaxed,
        );
    } else {
        // Passthrough: zero out meters. Sidechain meter sits at the silence
        // floor since the chain didn't run.
        state
            .gate_reduction
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        state
            .deesser_reduction
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        state
            .deesser_sidechain_db
            .store(METER_FLOOR_DB.to_bits(), Ordering::Relaxed);
        state
            .comp_reduction
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        state
            .limiter_reduction
            .store(0.0f32.to_bits(), Ordering::Relaxed);
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_manager::Playback;
    use crate::rt::AudioRing;
    use approx::assert_relative_eq;

    // ── OutputRenderer ───────────────────────────────────────────────────────

    const SR: f32 = 48_000.0;
    const BLOCK: usize = 256;

    struct Rig {
        state: Arc<AudioEngineState>,
        params: Arc<DspParams>,
        renderer: OutputRenderer,
    }

    impl Rig {
        fn new(processing: bool) -> Self {
            let state = Arc::new(AudioEngineState::new());
            state
                .processing_enabled
                .store(processing, Ordering::Relaxed);
            let params = Arc::new(DspParams::new());
            let renderer = OutputRenderer::new(
                state.clone(),
                ProcessorChain::new(params.clone()),
                MuteStage::new(params.clone(), SR),
                SR,
            );
            Self {
                state,
                params,
                renderer,
            }
        }

        /// Render one mic block into one output block of the same size.
        fn render(&mut self, mic_block: &[f32]) -> Vec<f32> {
            let mut out = mic_block.to_vec();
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

    fn assert_mute_silences_output(processing: bool) {
        let mut rig = Rig::new(processing);
        rig.params.set_muted(true);
        // 50 ms is far past the 2 ms mute-on ramp.
        let mut out = Vec::new();
        for _ in 0..10 {
            out = rig.render(&vec![0.5; BLOCK]);
        }
        assert!(
            out.iter().all(|&s| s == 0.0),
            "muted output not silent: {:?}",
            &out[..4]
        );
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

    /// Hand `clip` to the renderer and render silent-mic blocks until the
    /// virtual mic has faded out and the clip has started. Returns the
    /// playback and how many blocks of mic silence the chain saw first.
    fn start_playback(rig: &mut Rig, clip: &[f32]) -> (Arc<Playback>, usize) {
        let playback = Arc::new(Playback::new(clip, SR as u32));
        rig.state.set_playback(playback.clone());
        let mut fade_blocks = 0;
        while playback.monitor().is_empty() {
            assert!(fade_blocks < 100, "clip never started");
            rig.render(&[0.0; BLOCK]);
            fade_blocks += 1;
        }
        // The last of those blocks is the clip's first block.
        (playback, fade_blocks - 1)
    }

    fn is_silent(block: &[f32]) -> bool {
        block.iter().all(|&s| s == 0.0)
    }

    #[test]
    fn playback_goes_to_the_monitor_and_the_virtual_mic_gets_silence() {
        let mut rig = Rig::new(false);
        let clip = sine(BLOCK * 2, 0.7);
        let (playback, _) = start_playback(&mut rig, &clip);

        let out = rig.render(&vec![0.3; BLOCK]);

        assert!(is_silent(&out), "clip or mic leaked to the virtual mic");
        assert_eq!(drain(playback.monitor()), playback.clip());
    }

    #[test]
    fn virtual_mic_fades_out_before_the_clip_starts() {
        let mut rig = Rig::new(false);
        let playback = Arc::new(Playback::new(&[0.7; BLOCK], SR as u32));
        rig.state.set_playback(playback.clone());

        let mut faded = Vec::new();
        while !rig.renderer.listen_back_fade.is_silent() {
            assert!(faded.len() < BLOCK * 20, "fade never completed");
            faded.extend(rig.render(&[0.5; BLOCK]));
            assert!(
                playback.monitor().is_empty(),
                "clip started before the fade-out ended"
            );
        }

        assert!(
            faded[0] > 0.45,
            "fade starts from the live level, got {}",
            faded[0]
        );
        assert_eq!(*faded.last().unwrap(), 0.0);
        assert!(
            faded.windows(2).all(|w| w[1] <= w[0]),
            "fade-out must be monotonic"
        );
        // The 2 ms ramp: done within ~20 ms, not an abrupt cut.
        assert!(
            faded.len() > 1 && faded.len() <= BLOCK * 4,
            "fade took {} samples",
            faded.len()
        );

        rig.render(&[0.5; BLOCK]);
        assert_eq!(drain(playback.monitor()), playback.clip());
    }

    #[test]
    fn live_mic_fades_back_in_when_playback_stops_without_a_backlog() {
        let mut rig = Rig::new(false);
        start_playback(&mut rig, &vec![0.7; BLOCK * 4]);
        let out = rig.render(&vec![0.1; BLOCK]);
        assert!(is_silent(&out));

        // What stop_playback does.
        rig.state.clear_playback();

        let mut resumed = Vec::new();
        for _ in 0..30 {
            resumed.extend(rig.render(&[0.4; BLOCK]));
        }
        assert!(
            resumed[0] < 0.01,
            "live mic must not snap back, got {}",
            resumed[0]
        );
        assert!(
            resumed.windows(2).all(|w| w[1] >= w[0]),
            "fade-in must be monotonic"
        );
        assert_eq!(
            &resumed[resumed.len() - BLOCK..],
            &[0.4; BLOCK][..],
            "back to the bit-exact live mic"
        );
    }

    /// Listen-back keeps the virtual mic silent, but the mic FIFO must
    /// still be read every block or a stale backlog plays after the clip.
    #[test]
    fn mic_fifo_is_drained_during_listen_back() {
        let mut rig = Rig::new(false);
        let bridge = Arc::new(ClockBridge::new(BRIDGE_CAPACITY));
        let mut mic = DriftReader::new(bridge.clone(), SR);
        let mut out = vec![0.0; BLOCK];
        let mut blocks = 0;
        while !mic.is_live() {
            assert!(blocks < 200, "drift reader never went live");
            bridge.push(&[0.2; BLOCK]);
            rig.renderer.render_from(&mut mic, &mut out);
            blocks += 1;
        }
        let steady = bridge.len();

        // A clip far longer than the run below, with the headphones never
        // taking any of it, so it stays pending throughout.
        let playback = Arc::new(Playback::new(&vec![0.7; BLOCK * 2_000], SR as u32));
        rig.state.set_playback(playback);
        for _ in 0..200 {
            bridge.push(&[0.2; BLOCK]);
            rig.renderer.render_from(&mut mic, &mut out);
            assert!(
                bridge.len() <= steady + BLOCK,
                "mic backing up during listen-back: {} > {steady} + {BLOCK}",
                bridge.len(),
            );
        }
        assert!(
            is_silent(&out),
            "virtual mic must stay silent during listen-back"
        );
    }

    #[test]
    fn clip_follows_the_headphones_without_losing_samples() {
        let mut rig = Rig::new(false);
        // Longer than the monitor ring, and the headphones take nothing for a
        // while (a slow-starting Bluetooth device, say).
        let clip: Vec<f32> = (0..BLOCK * 48)
            .map(|i| i as f32 / (BLOCK * 48) as f32)
            .collect();
        let (playback, _) = start_playback(&mut rig, &clip);

        for _ in 0..100 {
            let out = rig.render(&[0.3; BLOCK]);
            assert!(
                is_silent(&out),
                "virtual mic must stay silent while the clip waits"
            );
        }
        let mut heard = drain(playback.monitor());
        assert!(
            heard.len() < clip.len(),
            "clip advanced past what the headphones could take"
        );

        // Now the headphones take every block as it comes, past the end of
        // the clip and into the next pass.
        while heard.len() < clip.len() * 2 {
            rig.render(&[0.3; BLOCK]);
            heard.extend(drain(playback.monitor()));
        }
        let played = playback.clip();
        assert_eq!(
            &heard[..clip.len()],
            played,
            "every sample delivered, in order"
        );
        assert_eq!(
            &heard[clip.len()..clip.len() * 2],
            played,
            "then the clip again, straight after"
        );
    }

    /// The headphones pull 4 render blocks at a time, a render block out of
    /// phase with the virtual device: without a cushion each pull would find
    /// one block short and play a gap inside the clip or at the loop seam.
    #[test]
    fn headphones_pulling_bigger_blocks_hear_no_gaps_inside_the_clip() {
        const HP_BLOCK: usize = BLOCK * 4;
        let mut rig = Rig::new(false);
        let len = BLOCK * 40 + BLOCK / 3;
        let clip: Vec<f32> = (0..len)
            .map(|i| 0.1 + 0.5 * i as f32 / len as f32)
            .collect();
        let playback = Arc::new(Playback::new(&clip, SR as u32));
        rig.state.set_playback(playback.clone());
        while !rig.renderer.listen_back_fade.is_silent() {
            rig.render(&[0.0; BLOCK]);
        }

        let mut primed = false;
        let mut heard = Vec::new();
        rig.render(&[0.0; BLOCK]);
        for _ in 0..200 {
            let mut pull = [f32::NAN; HP_BLOCK];
            playback.fill_headphones(&mut pull, &mut primed);
            heard.extend_from_slice(&pull);
            for _ in 0..HP_BLOCK / BLOCK {
                rig.render(&[0.0; BLOCK]);
            }
        }

        // Three passes back to back, from wherever the first one starts.
        let played = playback.clip().repeat(3);
        assert!(
            heard.windows(played.len()).any(|w| w == played.as_slice()),
            "gap or glitch inside the clip or at the loop seam"
        );
    }

    #[test]
    fn playback_is_processed_exactly_once() {
        let mut rig = Rig::new(true);
        rig.make_chain_audible();
        let clip = sine(BLOCK * 4, 0.9);
        let (playback, fade_blocks) = start_playback(&mut rig, &clip);
        for _ in 0..3 {
            rig.render(&[0.0; BLOCK]);
        }

        // The same clip through one fresh chain, block by block, after the
        // same run of mic silence the renderer's chain saw during the fade.
        let mut reference = ProcessorChain::new(rig.params.clone());
        for _ in 0..fade_blocks {
            reference.process(&mut [0.0; BLOCK], SR);
        }
        let mut expected = playback.clip().to_vec();
        for block in expected.chunks_mut(BLOCK) {
            reference.process(block, SR);
        }
        assert_ne!(
            expected,
            playback.clip(),
            "chain should have changed the clip"
        );
        assert_eq!(drain(playback.monitor()), expected);
    }

    #[test]
    fn mute_does_not_silence_listen_back() {
        let mut rig = Rig::new(false);
        rig.params.set_muted(true);
        let clip = vec![0.25; BLOCK];
        let (playback, _) = start_playback(&mut rig, &clip);
        assert_eq!(drain(playback.monitor()), playback.clip());
    }

    #[test]
    fn recording_during_playback_records_the_mic_not_the_clip() {
        let mut rig = Rig::new(false);
        rig.state
            .set_playback(Arc::new(Playback::new(&vec![0.7; BLOCK], SR as u32)));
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
