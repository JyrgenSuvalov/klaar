/// Record & playback for listening back to your own mic.
///
/// Architecture:
/// - **Recording**: the output render callback appends the raw (pre-chain)
///   mic signal to an [`AudioRing`] sized for the take's maximum length;
///   samples past the limit are dropped. Stop withdraws the ring from the
///   callback, drains it and writes a WAV file via `hound`.
/// - **Playback**: the WAV is loaded into a [`Playback`] and handed to the
///   output render callback, which runs it through the DSP chain once (as
///   the call would hear it) and pushes the result to a monitoring ring. A
///   separate CoreAudio output unit on the user's headphone device plays
///   that ring. The virtual mic fades to silence meanwhile. The clip plays
///   once, at the pace the headphones take it; [`RecordingManager::poll_playback`]
///   notices the end and releases the headphone unit.
///
/// All IPC commands run on non-real-time threads. Buffers cross to the audio
/// threads only via `AudioEngineState`'s handoff slots and the `Arc`
/// captured by the headphone callback.
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use coreaudio::audio_unit::audio_format::LinearPcmFlags;
use coreaudio::audio_unit::macos_helpers::audio_unit_from_device_id;
use coreaudio::audio_unit::render_callback::{self, data};
use coreaudio::audio_unit::{AudioUnit, Element, SampleFormat, Scope, StreamFormat};
use coreaudio::sys::kAudioUnitProperty_StreamFormat;

use uuid::Uuid;

use crate::engine_state::AudioEngineState;
use crate::rt::AudioRing;

/// Monitoring hop (render callback → headphone callback): ~170 ms at 48 kHz.
const MONITOR_RING_CAPACITY: usize = 8192;

/// How much processed clip the headphone side waits for before it starts
/// (and restarts after an underrun) playing. The two devices' callbacks run
/// at different block sizes and phases; without this cushion every time the
/// headphones ask for more than has arrived the shortfall is a gap in the
/// middle of the clip.
const MONITOR_PRIME: Duration = Duration::from_millis(30);

/// How long past the clip's own length a playback may run before
/// `poll_playback` gives up on it. Covers a slow-starting output (Bluetooth
/// headsets can take a good fraction of a second) plus the monitor ring's
/// latency; it only matters when the headphones stop taking audio.
const PLAYBACK_GRACE: Duration = Duration::from_secs(2);

// ────────────────────────────────────────────────────────────────────────────
// Playback — shared between the command thread and two audio callbacks
// ────────────────────────────────────────────────────────────────────────────

/// What the render callback did with one block of a [`Playback`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipBlock {
    /// The next stretch of the clip was written to the block.
    Played,
    /// The clip has more to play but the caller isn't ready or the monitor
    /// ring has no room for a block; the block was left untouched.
    Waiting,
    /// The whole clip has been played; the block was left untouched.
    Exhausted,
}

/// One listen-back of a recording.
///
/// Producer/consumer roles: the command thread fills `clip` before
/// publishing; the output render callback consumes `clip` and produces
/// `monitor`; the headphone callback consumes `monitor`.
pub struct Playback {
    /// Raw recorded samples still to be played.
    clip: AudioRing,
    /// Chain-processed clip on its way to the headphones.
    monitor: AudioRing,
    /// Set by the render callback once `clip` has run dry.
    clip_done: AtomicBool,
    /// Real-time length of the whole clip.
    duration: Duration,
    /// [`MONITOR_PRIME`] in samples at the clip's rate.
    prime_samples: usize,
}

impl Playback {
    pub fn new(samples: &[f32], sample_rate: u32) -> Self {
        Self {
            clip: AudioRing::filled_with(samples),
            monitor: AudioRing::new(MONITOR_RING_CAPACITY),
            clip_done: AtomicBool::new(false),
            duration: Duration::from_secs_f64(samples.len() as f64 / f64::from(sample_rate.max(1))),
            prime_samples: (MONITOR_PRIME.as_secs_f64() * f64::from(sample_rate)) as usize,
        }
    }

    /// Render callback: write the next stretch of the clip into `out`,
    /// padding a short final block with silence.
    ///
    /// The clip only advances when `ready` and the monitor ring has room for
    /// the whole block, so it plays at the pace the headphones take it and
    /// no sample is dropped when they start late or stall. Real-time safe.
    #[inline]
    pub fn next_block(&self, out: &mut [f32], ready: bool) -> ClipBlock {
        if self.clip.is_empty() {
            self.clip_done.store(true, Ordering::Release);
            return ClipBlock::Exhausted;
        }
        // A block bigger than the whole ring takes only a ring's worth of
        // the clip (once the ring is empty); the rest of the block is
        // silence, so nothing taken from the clip can be dropped on push.
        let take = out.len().min(self.monitor.capacity());
        let room = self.monitor.capacity() - self.monitor.len();
        if !ready || room < take {
            return ClipBlock::Waiting;
        }
        let n = self.clip.pop(&mut out[..take]);
        out[n..].fill(0.0);
        ClipBlock::Played
    }

    /// Headphone callback: fill `out` from the monitor ring. `primed` is the
    /// callback's own state, starting `false`.
    ///
    /// Plays silence until the ring holds a cushion of at least one block
    /// and [`MONITOR_PRIME`] (or the clip has been fully rendered), then
    /// plays from it. An underrun mid-clip drops back to priming, so a late
    /// render turns into one longer pause rather than a run of gaps.
    /// Real-time safe.
    #[inline]
    pub fn fill_headphones(&self, out: &mut [f32], primed: &mut bool) {
        let clip_done = self.clip_done.load(Ordering::Acquire);
        if !*primed {
            // Room-gated pushes may never quite fill the ring, so never ask
            // for more than half of it.
            let cushion = self
                .prime_samples
                .max(out.len())
                .min(self.monitor.capacity() / 2);
            if !clip_done && self.monitor.len() < cushion {
                out.fill(0.0);
                return;
            }
            *primed = true;
        }
        let n = self.monitor.pop(out);
        out[n..].fill(0.0);
        if n < out.len() && !clip_done {
            *primed = false;
        }
    }

    /// The processed-clip ring: pushed by the render callback, popped by the
    /// headphone callback.
    #[inline]
    pub fn monitor(&self) -> &AudioRing {
        &self.monitor
    }

    /// Whether the whole clip has been rendered and the headphones have
    /// taken all of it.
    pub fn is_finished(&self) -> bool {
        self.clip_done.load(Ordering::Acquire) && self.monitor.is_empty()
    }
}

/// Whether a playback that has been running for `elapsed` is over: nothing
/// is rendering it, it has played out, or it has overrun its length by more
/// than [`PLAYBACK_GRACE`] (the headphones stopped taking audio).
fn playback_over(playback: &Playback, rendering: bool, elapsed: Duration) -> bool {
    !rendering || playback.is_finished() || elapsed > playback.duration + PLAYBACK_GRACE
}

/// Copy out everything currently in `ring`.
fn drain(ring: &AudioRing) -> Vec<f32> {
    let mut samples = vec![0.0; ring.len()];
    let n = ring.pop(&mut samples);
    samples.truncate(n);
    samples
}

// ────────────────────────────────────────────────────────────────────────────
// RecordingManager — owns recording/playback state
// ────────────────────────────────────────────────────────────────────────────

/// A playback in progress: the headphone unit and the clip it plays.
struct ActivePlayback {
    unit: AudioUnit,
    playback: Arc<Playback>,
    started: Instant,
}

/// Manages record and playback lifecycle.
///
/// Designed to be wrapped in a Mutex and managed by Tauri — all methods
/// are called from the command thread, never the audio thread.
pub struct RecordingManager {
    /// Directory for WAV files
    recordings_dir: PathBuf,
    /// Current recording buffer (Some while recording)
    buffer: Option<Arc<AudioRing>>,
    /// Whether recording is logically active (command-thread bookkeeping only;
    /// the audio callback sees the buffer through `AudioEngineState`).
    recording_active: bool,
    /// Sample rate for the current/last recording
    sample_rate: u32,
    /// ID of the last completed recording
    last_recording_id: Option<String>,
    /// Some while a clip is playing to the headphones
    playback: Option<ActivePlayback>,
}

impl RecordingManager {
    /// Create a new RecordingManager with the given base data directory.
    pub fn new(app_data_dir: &std::path::Path) -> Result<Self, String> {
        let recordings_dir = app_data_dir.join("recordings");
        fs::create_dir_all(&recordings_dir)
            .map_err(|e| format!("Failed to create recordings directory: {e}"))?;

        Ok(Self {
            recordings_dir,
            buffer: None,
            recording_active: false,
            sample_rate: 48000,
            last_recording_id: None,
            playback: None,
        })
    }

    /// Get the shared buffer for the audio callback (if allocated).
    #[allow(dead_code)]
    pub fn recording_buffer(&self) -> Option<Arc<AudioRing>> {
        self.buffer.clone()
    }

    /// Start recording. Allocates the buffer and returns it for the audio callback.
    /// The caller (command handler) is responsible for passing the buffer to
    /// `AudioEngineState::set_recording()`, which starts the audio thread
    /// writing to it.
    pub fn start_recording(
        &mut self,
        max_seconds: u32,
        sample_rate: u32,
    ) -> Result<Arc<AudioRing>, String> {
        if self.recording_active {
            return Err("Recording already active".to_string());
        }

        let max_seconds = max_seconds.clamp(1, 60);
        self.sample_rate = sample_rate;

        let capacity = max_seconds as usize * sample_rate as usize;
        let buffer = Arc::new(AudioRing::new(capacity));
        self.buffer = Some(buffer.clone());

        self.recording_active = true;
        log::info!("Recording started: max_seconds={max_seconds}, sample_rate={sample_rate}");

        Ok(buffer)
    }

    /// Stop recording and write the buffer to a WAV file.
    ///
    /// The caller must have withdrawn the buffer from the audio callback
    /// (`AudioEngineState::clear_recording`) first.
    ///
    /// Returns the recording ID (UUID).
    pub fn stop_recording(&mut self) -> Result<String, String> {
        if !self.recording_active {
            return Err("No active recording".to_string());
        }
        self.recording_active = false;

        let buffer = self.buffer.take().ok_or("No recording buffer")?;
        let samples = drain(&buffer);
        drop(buffer); // Release the buffer memory before the slow WAV write

        if samples.is_empty() {
            return Err("No samples recorded".to_string());
        }

        let id = Uuid::new_v4().to_string();
        let wav_path = self.recordings_dir.join(format!("{id}.wav"));

        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: self.sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };

        let mut writer = hound::WavWriter::create(&wav_path, spec)
            .map_err(|e| format!("Failed to create WAV file: {e}"))?;

        for &sample in &samples {
            writer
                .write_sample(sample)
                .map_err(|e| format!("Failed to write WAV sample: {e}"))?;
        }

        writer
            .finalize()
            .map_err(|e| format!("Failed to finalize WAV file: {e}"))?;

        let duration_s = samples.len() as f32 / self.sample_rate as f32;
        log::info!(
            "Recording saved: id={id}, duration={duration_s:.1}s, samples={}, path={}",
            samples.len(),
            wav_path.display()
        );

        self.last_recording_id = Some(id.clone());

        Ok(id)
    }

    /// Play a previously recorded WAV file to `output_device_uid` (the
    /// user's headphones), through the DSP chain.
    ///
    /// The clip is handed to the render callback only after the headphone
    /// unit is running, so any error leaves nothing playing.
    pub fn play_recording(
        &mut self,
        recording_id: &str,
        output_device_uid: &str,
        engine_state: &AudioEngineState,
    ) -> Result<(), String> {
        // Stop any existing playback first
        self.stop_playback(engine_state);

        let wav_path = self.recordings_dir.join(format!("{recording_id}.wav"));
        if !wav_path.exists() {
            return Err(format!("Recording '{recording_id}' not found"));
        }

        // Read WAV file
        let mut reader = hound::WavReader::open(&wav_path)
            .map_err(|e| format!("Failed to open WAV file: {e}"))?;
        let spec = reader.spec();
        let samples: Vec<f32> = reader
            .samples::<f32>()
            .collect::<Result<Vec<f32>, _>>()
            .map_err(|e| format!("Failed to read WAV samples: {e}"))?;

        if samples.is_empty() {
            return Err("Recording is empty".to_string());
        }

        // Validate sample rate matches the engine's negotiated rate
        let engine_sr = engine_state.get_sample_rate();
        if spec.sample_rate != engine_sr {
            return Err(format!(
                "Sample rate mismatch: recording is {} Hz but engine is {} Hz",
                spec.sample_rate, engine_sr
            ));
        }

        let playback = Arc::new(Playback::new(&samples, engine_sr));
        let unit = open_headphone_unit(output_device_uid, engine_sr, playback.clone())?;

        engine_state.set_playback(playback.clone());
        self.playback = Some(ActivePlayback {
            unit,
            playback,
            started: Instant::now(),
        });

        log::info!(
            "Playback started (through DSP chain): recording={recording_id}, device={output_device_uid}"
        );
        Ok(())
    }

    /// Stop active playback (idempotent).
    pub fn stop_playback(&mut self, engine_state: &AudioEngineState) {
        // Return the virtual mic to the live signal first.
        engine_state.clear_playback();

        if let Some(ActivePlayback { mut unit, .. }) = self.playback.take() {
            // Dropping the unit stops and disposes it regardless; the
            // explicit stop is only to log a failure.
            if let Err(e) = unit.stop() {
                log::warn!("Failed to stop playback unit cleanly: {e}");
            }
            log::info!("Playback stopped");
        }
    }

    /// Report whether playback is still running, tearing it down if it has
    /// ended: the clip played out, the engine stopped (or never ran) so
    /// nothing is rendering it, or the headphones stopped taking audio and
    /// the clip overran its length by more than [`PLAYBACK_GRACE`].
    pub fn poll_playback(
        &mut self,
        engine_state: &AudioEngineState,
        engine_running: bool,
    ) -> bool {
        let Some(active) = &self.playback else {
            return false;
        };
        let rendering = engine_running && engine_state.is_playback_set();
        if !playback_over(&active.playback, rendering, active.started.elapsed()) {
            return true;
        }
        self.stop_playback(engine_state);
        false
    }

    /// Delete a recording's WAV file from disk (idempotent).
    pub fn delete_recording(&self, recording_id: &str) -> Result<(), String> {
        let wav_path = self.recordings_dir.join(format!("{recording_id}.wav"));
        if wav_path.exists() {
            fs::remove_file(&wav_path)
                .map_err(|e| format!("Failed to delete recording: {e}"))?;
            log::info!("Recording deleted: {recording_id}");
        }
        Ok(())
    }

    /// Delete recordings older than 24 hours. Called on app launch.
    pub fn cleanup_old_recordings(&self) -> Result<u32, String> {
        let mut deleted = 0u32;
        let cutoff = std::time::SystemTime::now()
            - std::time::Duration::from_secs(24 * 60 * 60);

        let entries = fs::read_dir(&self.recordings_dir)
            .map_err(|e| format!("Failed to read recordings dir: {e}"))?;

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("wav") {
                continue;
            }
            if let Ok(meta) = fs::metadata(&path) {
                if let Ok(modified) = meta.modified() {
                    if modified < cutoff && fs::remove_file(&path).is_ok() {
                        deleted += 1;
                        log::info!("Cleaned up old recording: {}", path.display());
                    }
                }
            }
        }

        if deleted > 0 {
            log::info!("Cleaned up {deleted} old recording(s)");
        }
        Ok(deleted)
    }

    /// Whether recording is currently active.
    #[allow(dead_code)]
    pub fn is_recording(&self) -> bool {
        self.recording_active
    }

    /// Whether playback is currently active.
    #[allow(dead_code)]
    pub fn is_playing(&self) -> bool {
        self.playback.is_some()
    }
}

/// Open and start an output unit on `device_uid` that plays
/// `playback.monitor()`. It outputs silence until the render callback starts
/// filling the monitor ring.
fn open_headphone_unit(
    device_uid: &str,
    sample_rate: u32,
    playback: Arc<Playback>,
) -> Result<AudioUnit, String> {
    let device_id = crate::device_manager::get_device_id_by_uid(device_uid)?;

    let mut unit = audio_unit_from_device_id(device_id, false)
        .map_err(|e| format!("Failed to open playback device: {e}"))?;

    let stream_format = StreamFormat {
        sample_rate: sample_rate as f64,
        sample_format: SampleFormat::F32,
        flags: LinearPcmFlags::IS_FLOAT | LinearPcmFlags::IS_PACKED | LinearPcmFlags::IS_NON_INTERLEAVED,
        channels: 1,
    };

    let asbd = stream_format.to_asbd();
    unit.set_property(
        kAudioUnitProperty_StreamFormat,
        Scope::Input,
        Element::Output,
        Some(&asbd),
    )
    .map_err(|e| format!("Failed to set playback stream format: {e}"))?;

    type OutputArgs = render_callback::Args<data::NonInterleaved<f32>>;

    let mut primed = false;
    unit.set_render_callback(move |args: OutputArgs| {
        let num_frames = args.num_frames;
        let mut data = args.data;
        let mut channels = data.channels_mut();

        if let Some(first) = channels.next() {
            let first = &mut first[..num_frames];
            playback.fill_headphones(first, &mut primed);
            // The stream format is mono; mirror defensively if the device
            // ever hands us more channels.
            for channel in channels {
                channel[..num_frames].copy_from_slice(first);
            }
        }

        Ok(())
    })
    .map_err(|e| format!("Failed to set monitoring callback: {e}"))?;

    unit.initialize()
        .map_err(|e| format!("Failed to initialize monitoring AudioUnit: {e}"))?;

    unit.start()
        .map_err(|e| format!("Failed to start monitoring playback: {e}"))?;

    Ok(unit)
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 100;

    fn manager() -> (tempfile::TempDir, RecordingManager) {
        let dir = tempfile::tempdir().unwrap();
        let mgr = RecordingManager::new(dir.path()).unwrap();
        (dir, mgr)
    }

    /// Record `samples` the way the commands do and return the new ID.
    fn record(mgr: &mut RecordingManager, state: &AudioEngineState, samples: &[f32]) -> String {
        let buffer = mgr.start_recording(1, SR).unwrap();
        state.set_recording(Some(buffer));
        state.with_recording(|ring| ring.push(samples)).unwrap();
        state.clear_recording();
        mgr.stop_recording().unwrap()
    }

    fn engine_state() -> AudioEngineState {
        let state = AudioEngineState::new();
        state.set_sample_rate(SR);
        state
    }

    #[test]
    fn recording_round_trips_through_wav() {
        let (_dir, mut mgr) = manager();
        let state = engine_state();
        let samples: Vec<f32> = (0..60).map(|i| i as f32 / 100.0).collect();
        let id = record(&mut mgr, &state, &samples);

        let wav = mgr.recordings_dir.join(format!("{id}.wav"));
        let mut reader = hound::WavReader::open(wav).unwrap();
        assert_eq!(reader.spec().sample_rate, SR);
        let read: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
        assert_eq!(read, samples);
    }

    #[test]
    fn recording_keeps_at_most_max_seconds() {
        let (_dir, mut mgr) = manager();
        let state = engine_state();
        // 1 s at 100 Hz = 100 samples; offer 150.
        let samples: Vec<f32> = (0..150).map(|i| i as f32).collect();
        let id = record(&mut mgr, &state, &samples);

        let wav = mgr.recordings_dir.join(format!("{id}.wav"));
        let read: Vec<f32> = hound::WavReader::open(wav)
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect();
        assert_eq!(read, samples[..100]);
    }

    #[test]
    fn stop_without_samples_is_an_error() {
        let (_dir, mut mgr) = manager();
        let state = engine_state();
        let buffer = mgr.start_recording(1, SR).unwrap();
        state.set_recording(Some(buffer));
        state.clear_recording();
        assert!(mgr.stop_recording().is_err());
        assert!(!mgr.is_recording());
    }

    /// A failure while opening the headphone device must not leave the clip
    /// handed to the render callback (which would silence the virtual mic
    /// with nothing to show for it).
    #[test]
    fn failed_play_leaves_nothing_playing() {
        let (_dir, mut mgr) = manager();
        let state = engine_state();
        let id = record(&mut mgr, &state, &[0.5; 50]);

        let result = mgr.play_recording(&id, "no-such-device-uid", &state);

        assert!(result.is_err());
        assert!(!state.is_playback_set());
        assert!(!mgr.is_playing());
        assert!(!mgr.poll_playback(&state, true));
    }

    #[test]
    fn play_rejects_a_sample_rate_mismatch_before_touching_state() {
        let (_dir, mut mgr) = manager();
        let state = engine_state();
        let id = record(&mut mgr, &state, &[0.5; 50]);
        state.set_sample_rate(48_000);

        let err = mgr.play_recording(&id, "no-such-device-uid", &state).unwrap_err();
        assert!(err.contains("Sample rate mismatch"), "{err}");
        assert!(!state.is_playback_set());
    }

    // ── Playback ────────────────────────────────────────────────────────────

    #[test]
    fn playback_plays_the_clip_once_then_reports_done() {
        let pb = Playback::new(&[1.0, 2.0, 3.0, 4.0, 5.0], SR);
        let mut block = [9.0f32; 3];

        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(block, [1.0, 2.0, 3.0]);
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(block, [4.0, 5.0, 0.0], "short final block is padded with silence");
        assert!(!pb.is_finished(), "end not yet observed");

        block = [9.0; 3];
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Exhausted, "no looping");
        assert_eq!(block, [9.0; 3], "exhausted clip leaves the buffer alone");
        assert!(pb.is_finished());
    }

    #[test]
    fn playback_is_not_finished_until_the_monitor_drains() {
        let pb = Playback::new(&[1.0], SR);
        let mut block = [0.0f32; 4];
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        pb.monitor().push(&block);
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Exhausted);
        assert!(!pb.is_finished(), "headphones still have samples to play");

        let mut out = [0.0f32; 4];
        pb.monitor().pop(&mut out);
        assert!(pb.is_finished());
    }

    #[test]
    fn zero_length_block_does_not_end_the_clip() {
        let pb = Playback::new(&[1.0, 2.0], SR);
        assert_ne!(pb.next_block(&mut [], true), ClipBlock::Exhausted);
        assert!(!pb.is_finished());

        let mut block = [0.0f32; 2];
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(block, [1.0, 2.0]);
    }

    #[test]
    fn clip_waits_while_not_ready_or_the_monitor_is_full() {
        let pb = Playback::new(&[0.5; MONITOR_RING_CAPACITY * 2], SR);
        let mut block = [9.0f32; 64];

        assert_eq!(pb.next_block(&mut block, false), ClipBlock::Waiting);
        assert_eq!(block, [9.0; 64], "waiting leaves the block alone");

        pb.monitor().push(&[0.0; MONITOR_RING_CAPACITY - 63]);
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Waiting, "63 free < 64");

        let mut sink = [0.0f32; 1];
        pb.monitor().pop(&mut sink);
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
    }

    #[test]
    fn block_bigger_than_the_monitor_takes_only_what_the_monitor_holds() {
        let clip: Vec<f32> = (0..MONITOR_RING_CAPACITY * 2).map(|i| i as f32).collect();
        let pb = Playback::new(&clip, SR);
        let mut block = vec![9.0f32; MONITOR_RING_CAPACITY + 100];

        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(&block[..MONITOR_RING_CAPACITY], &clip[..MONITOR_RING_CAPACITY]);
        assert!(block[MONITOR_RING_CAPACITY..].iter().all(|&s| s == 0.0));
        assert_eq!(pb.monitor().push(&block), MONITOR_RING_CAPACITY);

        drain(pb.monitor());
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(
            &block[..MONITOR_RING_CAPACITY],
            &clip[MONITOR_RING_CAPACITY..],
            "the clip resumes where the previous block stopped: nothing was dropped"
        );
    }

    /// 30 ms at the test rate of 100 Hz rounds to 3 samples, so the cushion
    /// is set by the block size here.
    #[test]
    fn headphones_wait_for_a_cushion_before_playing() {
        let pb = Playback::new(&[0.5; 40], SR);
        let mut primed = false;
        let mut out = [9.0f32; 8];

        pb.monitor().push(&[0.5; 7]);
        pb.fill_headphones(&mut out, &mut primed);
        assert_eq!(out, [0.0; 8], "less than a block buffered: stay silent");
        assert!(!primed);
        assert_eq!(pb.monitor().len(), 7, "priming consumes nothing");

        pb.monitor().push(&[0.5; 1]);
        pb.fill_headphones(&mut out, &mut primed);
        assert!(primed);
        assert_eq!(out, [0.5; 8]);
    }

    #[test]
    fn underrun_mid_clip_re_primes() {
        let pb = Playback::new(&[0.5; 40], SR);
        let mut primed = true;
        let mut out = [9.0f32; 8];

        pb.monitor().push(&[0.5; 3]);
        pb.fill_headphones(&mut out, &mut primed);
        assert_eq!(out, [0.5, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(!primed, "underrun while the clip is still playing");

        pb.monitor().push(&[0.5; 5]);
        pb.fill_headphones(&mut out, &mut primed);
        assert_eq!(out, [0.0; 8], "waits for a full cushion again");
    }

    #[test]
    fn the_tail_plays_without_a_full_cushion_once_the_clip_is_rendered() {
        let pb = Playback::new(&[0.5; 3], SR);
        let mut block = [0.0f32; 4];
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        pb.monitor().push(&block[..3]);
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Exhausted);

        let mut primed = false;
        let mut out = [9.0f32; 8];
        pb.fill_headphones(&mut out, &mut primed);
        assert_eq!(out, [0.5, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(pb.is_finished());
    }

    #[test]
    fn playback_over_when_unrendered_finished_or_overdue() {
        let clip = [0.0; SR as usize]; // 1 s
        let pb = Playback::new(&clip, SR);
        let on_time = Duration::from_millis(500);

        assert!(!playback_over(&pb, true, on_time));
        assert!(playback_over(&pb, false, on_time), "engine stopped");
        assert!(
            !playback_over(&pb, true, Duration::from_secs(1) + PLAYBACK_GRACE),
            "still within the grace period"
        );
        assert!(
            playback_over(&pb, true, Duration::from_secs(1) + PLAYBACK_GRACE + Duration::from_millis(1)),
            "headphones stalled: give up after length + grace"
        );

        let done = Playback::new(&[1.0], SR);
        let mut block = [0.0f32; 1];
        done.next_block(&mut block, true);
        done.next_block(&mut block, true);
        assert!(playback_over(&done, true, Duration::ZERO), "played out");
    }
}
