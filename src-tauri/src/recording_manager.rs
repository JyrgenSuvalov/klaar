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
///   that ring. The virtual mic fades to silence meanwhile. The clip loops
///   until Stop, at the pace the headphones take it, and every pass goes
///   through the current settings, so knob changes are heard on the next
///   block; [`RecordingManager::poll_playback`] releases the headphone unit
///   if the engine stops or the headphones stop taking audio.
///
/// All IPC commands run on non-real-time threads. Buffers cross to the audio
/// threads only via `AudioEngineState`'s handoff slots and the `Arc`
/// captured by the headphone callback.
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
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

/// Fade applied to each end of the clip so the loop seam doesn't click.
const SEAM_FADE: Duration = Duration::from_millis(5);

/// How long the headphones may go without taking any audio before
/// `poll_playback` gives up on a playback. Covers a slow-starting output
/// (Bluetooth headsets can take a good fraction of a second); a looping clip
/// never ends by itself, so this only matters when the headphones stop.
const PLAYBACK_GRACE: Duration = Duration::from_secs(2);

// ────────────────────────────────────────────────────────────────────────────
// Playback — shared between the command thread and two audio callbacks
// ────────────────────────────────────────────────────────────────────────────

/// What the render callback did with one block of a [`Playback`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipBlock {
    /// The next stretch of the clip was written to the block.
    Played,
    /// The caller isn't ready or the monitor ring has no room for a block;
    /// the block was left untouched.
    Waiting,
}

/// One listen-back of a recording, looping until it is stopped.
///
/// Roles: the command thread builds `clip` before publishing and never
/// writes it again; the output render callback reads `clip` (advancing
/// `pos`) and produces `monitor`; the headphone callback consumes `monitor`
/// and counts what it took in `played`.
pub struct Playback {
    /// The recorded samples, faded in and out at the ends ([`SEAM_FADE`])
    /// so the loop seam is silent rather than a click.
    clip: Box<[f32]>,
    /// Read position in `clip`; only the render callback touches it.
    pos: AtomicUsize,
    /// Chain-processed clip on its way to the headphones.
    monitor: AudioRing,
    /// Samples the headphones have taken from `monitor`, so a stalled
    /// output can be noticed.
    played: AtomicU64,
    /// [`MONITOR_PRIME`] in samples at the clip's rate.
    prime_samples: usize,
}

impl Playback {
    pub fn new(samples: &[f32], sample_rate: u32) -> Self {
        let mut clip: Box<[f32]> = samples.into();
        let fade =
            ((SEAM_FADE.as_secs_f64() * f64::from(sample_rate)) as usize).min(clip.len() / 2);
        apply_seam_fades(&mut clip, fade);
        Self {
            clip,
            pos: AtomicUsize::new(0),
            monitor: AudioRing::new(MONITOR_RING_CAPACITY),
            played: AtomicU64::new(0),
            prime_samples: (MONITOR_PRIME.as_secs_f64() * f64::from(sample_rate)) as usize,
        }
    }

    /// Render callback: write the next stretch of the clip into `out`,
    /// wrapping to its start (as often as needed) at the end.
    ///
    /// The clip only advances when `ready` and the monitor ring has room for
    /// the whole block, so it plays at the pace the headphones take it and
    /// no sample is dropped when they start late or stall. Real-time safe.
    #[inline]
    pub fn next_block(&self, out: &mut [f32], ready: bool) -> ClipBlock {
        // A block bigger than the whole ring takes only a ring's worth of
        // the clip (once the ring is empty); the rest of the block is
        // silence, so nothing taken from the clip can be dropped on push.
        let take = out.len().min(self.monitor.capacity());
        let room = self.monitor.capacity() - self.monitor.len();
        if !ready || room < take {
            return ClipBlock::Waiting;
        }
        let len = self.clip.len();
        if len == 0 {
            out.fill(0.0);
            return ClipBlock::Played;
        }
        let mut pos = self.pos.load(Ordering::Relaxed);
        let mut written = 0;
        while written < take {
            let n = (take - written).min(len - pos);
            out[written..written + n].copy_from_slice(&self.clip[pos..pos + n]);
            written += n;
            pos = (pos + n) % len;
        }
        self.pos.store(pos, Ordering::Relaxed);
        out[take..].fill(0.0);
        ClipBlock::Played
    }

    /// Headphone callback: fill `out` from the monitor ring. `primed` is the
    /// callback's own state, starting `false`.
    ///
    /// Plays silence until the ring holds a cushion of at least one block
    /// and [`MONITOR_PRIME`], then plays from it. An underrun drops back to
    /// priming, so a late render turns into one longer pause rather than a
    /// run of gaps. Real-time safe.
    #[inline]
    pub fn fill_headphones(&self, out: &mut [f32], primed: &mut bool) {
        if !*primed {
            // Room-gated pushes may never quite fill the ring, so never ask
            // for more than half of it.
            let cushion = self
                .prime_samples
                .max(out.len())
                .min(self.monitor.capacity() / 2);
            if self.monitor.len() < cushion {
                out.fill(0.0);
                return;
            }
            *primed = true;
        }
        let n = self.monitor.pop(out);
        out[n..].fill(0.0);
        self.played.fetch_add(n as u64, Ordering::Relaxed);
        if n < out.len() {
            *primed = false;
        }
    }

    /// The processed-clip ring: pushed by the render callback, popped by the
    /// headphone callback.
    #[inline]
    pub fn monitor(&self) -> &AudioRing {
        &self.monitor
    }

    /// The clip as it plays: the recording with its seam fades.
    #[cfg(test)]
    pub fn clip(&self) -> &[f32] {
        &self.clip
    }

    /// Samples the headphones have taken so far.
    pub fn played(&self) -> u64 {
        self.played.load(Ordering::Relaxed)
    }
}

/// Fade the first and last `fade` samples of `clip` from and to silence, so
/// looping it has no step at the seam.
fn apply_seam_fades(clip: &mut [f32], fade: usize) {
    let len = clip.len();
    for i in 0..fade {
        let gain = i as f32 / fade as f32;
        clip[i] *= gain;
        clip[len - 1 - i] *= gain;
    }
}

/// When the headphones last took audio from a playback.
struct Progress {
    played: u64,
    at: Instant,
}

impl Progress {
    fn new(now: Instant) -> Self {
        Self { played: 0, at: now }
    }

    /// Record the headphones' `played` count at `now`; returns how long it
    /// has been since it last moved.
    fn observe(&mut self, played: u64, now: Instant) -> Duration {
        if played != self.played {
            self.played = played;
            self.at = now;
        }
        now.saturating_duration_since(self.at)
    }
}

/// Whether a playback is over: nothing is rendering it, or the headphones
/// have taken no audio for longer than [`PLAYBACK_GRACE`].
fn playback_over(rendering: bool, since_progress: Duration) -> bool {
    !rendering || since_progress > PLAYBACK_GRACE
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
    progress: Progress,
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
            playback: None,
        })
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
            progress: Progress::new(Instant::now()),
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
    /// stopped working: the engine stopped (or never ran) so nothing is
    /// rendering it, or the headphones took no audio for longer than
    /// [`PLAYBACK_GRACE`]. The clip itself loops until stopped.
    pub fn poll_playback(&mut self, engine_state: &AudioEngineState, engine_running: bool) -> bool {
        let Some(active) = &mut self.playback else {
            return false;
        };
        let rendering = engine_running && engine_state.is_playback_set();
        let since_progress = active
            .progress
            .observe(active.playback.played(), Instant::now());
        if !playback_over(rendering, since_progress) {
            return true;
        }
        self.stop_playback(engine_state);
        false
    }

    /// Delete a recording's WAV file from disk (idempotent).
    pub fn delete_recording(&self, recording_id: &str) -> Result<(), String> {
        let wav_path = self.recordings_dir.join(format!("{recording_id}.wav"));
        if wav_path.exists() {
            fs::remove_file(&wav_path).map_err(|e| format!("Failed to delete recording: {e}"))?;
            log::info!("Recording deleted: {recording_id}");
        }
        Ok(())
    }

    /// Delete recordings older than 24 hours. Called on app launch.
    pub fn cleanup_old_recordings(&self) -> Result<u32, String> {
        let mut deleted = 0u32;
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60);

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

    #[cfg(test)]
    fn is_recording(&self) -> bool {
        self.recording_active
    }

    #[cfg(test)]
    fn is_playing(&self) -> bool {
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
        flags: LinearPcmFlags::IS_FLOAT
            | LinearPcmFlags::IS_PACKED
            | LinearPcmFlags::IS_NON_INTERLEAVED,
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

        let err = mgr
            .play_recording(&id, "no-such-device-uid", &state)
            .unwrap_err();
        assert!(err.contains("Sample rate mismatch"), "{err}");
        assert!(!state.is_playback_set());
    }

    // ── Playback ────────────────────────────────────────────────────────────

    // At the test rate of 100 Hz the 5 ms seam fade rounds to 0 samples, so
    // these clips play back exactly as recorded.

    #[test]
    fn playback_loops_the_clip() {
        let pb = Playback::new(&[1.0, 2.0, 3.0, 4.0, 5.0], SR);
        let mut block = [9.0f32; 3];

        let mut heard = Vec::new();
        for _ in 0..4 {
            assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
            heard.extend_from_slice(&block);
        }
        assert_eq!(
            heard,
            [1.0, 2.0, 3.0, 4.0, 5.0, 1.0, 2.0, 3.0, 4.0, 5.0, 1.0, 2.0],
            "wraps to the start, no gap at the seam"
        );
    }

    #[test]
    fn a_clip_shorter_than_a_block_repeats_within_the_block() {
        let pb = Playback::new(&[1.0, 2.0], SR);
        let mut block = [0.0f32; 5];
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(block, [1.0, 2.0, 1.0, 2.0, 1.0]);
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(
            block,
            [2.0, 1.0, 2.0, 1.0, 2.0],
            "carries on from position 1"
        );
    }

    #[test]
    fn zero_length_block_does_not_move_the_clip() {
        let pb = Playback::new(&[1.0, 2.0], SR);
        assert_eq!(pb.next_block(&mut [], true), ClipBlock::Played);

        let mut block = [0.0f32; 2];
        assert_eq!(pb.next_block(&mut block, true), ClipBlock::Played);
        assert_eq!(block, [1.0, 2.0]);
    }

    /// At 48 kHz the seam fade is 240 samples at each end: the loop joins
    /// silence to silence instead of stepping from the last sample to the
    /// first.
    #[test]
    fn the_loop_seam_is_faded() {
        let pb = Playback::new(&[1.0; 1000], 48_000);
        let mut once = [0.0f32; 1000];
        assert_eq!(pb.next_block(&mut once, true), ClipBlock::Played);

        assert_eq!(once[0], 0.0, "fades in from silence");
        assert_eq!(once[999], 0.0, "fades out to silence");
        assert!(
            once[..240].windows(2).all(|w| w[1] > w[0]),
            "rising fade-in"
        );
        assert!(
            once[760..].windows(2).all(|w| w[1] < w[0]),
            "falling fade-out"
        );
        assert!(once[240..760].iter().all(|&s| s == 1.0), "middle untouched");
    }

    #[test]
    fn a_very_short_clip_fades_over_at_most_half_its_length() {
        let pb = Playback::new(&[1.0; 10], 48_000);
        let mut once = [0.0f32; 10];
        pb.next_block(&mut once, true);
        assert_eq!(once, [0.0, 0.2, 0.4, 0.6, 0.8, 0.8, 0.6, 0.4, 0.2, 0.0]);
    }

    #[test]
    fn clip_waits_while_not_ready_or_the_monitor_is_full() {
        let pb = Playback::new(&[0.5; MONITOR_RING_CAPACITY * 2], SR);
        let mut block = [9.0f32; 64];

        assert_eq!(pb.next_block(&mut block, false), ClipBlock::Waiting);
        assert_eq!(block, [9.0; 64], "waiting leaves the block alone");

        pb.monitor().push(&[0.0; MONITOR_RING_CAPACITY - 63]);
        assert_eq!(
            pb.next_block(&mut block, true),
            ClipBlock::Waiting,
            "63 free < 64"
        );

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
        assert_eq!(
            &block[..MONITOR_RING_CAPACITY],
            &clip[..MONITOR_RING_CAPACITY]
        );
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
    fn headphones_count_what_they_take() {
        let pb = Playback::new(&[0.5; 40], SR);
        let mut primed = false;
        let mut out = [0.0f32; 8];

        pb.fill_headphones(&mut out, &mut primed);
        assert_eq!(pb.played(), 0, "priming takes nothing");

        pb.monitor().push(&[0.5; 13]);
        pb.fill_headphones(&mut out, &mut primed);
        pb.fill_headphones(&mut out, &mut primed);
        assert_eq!(pb.played(), 13, "a full block, then the 5 left");
    }

    #[test]
    fn progress_tracks_when_the_headphones_last_took_audio() {
        let t0 = Instant::now();
        let mut progress = Progress::new(t0);
        let s = Duration::from_secs;

        assert_eq!(progress.observe(0, t0 + s(1)), s(1), "nothing taken yet");
        assert_eq!(progress.observe(480, t0 + s(2)), Duration::ZERO, "moved");
        assert_eq!(
            progress.observe(480, t0 + s(5)),
            s(3),
            "stalled since t0 + 2 s"
        );
    }

    #[test]
    fn playback_over_when_unrendered_or_stalled() {
        assert!(!playback_over(true, Duration::ZERO));
        assert!(playback_over(false, Duration::ZERO), "engine stopped");
        assert!(
            !playback_over(true, PLAYBACK_GRACE),
            "still within the grace period"
        );
        assert!(
            playback_over(true, PLAYBACK_GRACE + Duration::from_millis(1)),
            "headphones stopped taking audio"
        );
    }
}
