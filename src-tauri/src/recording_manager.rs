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
///   that ring. The virtual mic carries silence meanwhile. The clip plays
///   once; [`RecordingManager::poll_playback`] notices the end and releases
///   the headphone unit.
///
/// All IPC commands run on non-real-time threads. Buffers cross to the audio
/// threads only via `AudioEngineState`'s handoff slots and the `Arc`
/// captured by the headphone callback.
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use coreaudio::audio_unit::audio_format::LinearPcmFlags;
use coreaudio::audio_unit::macos_helpers::audio_unit_from_device_id;
use coreaudio::audio_unit::render_callback::{self, data};
use coreaudio::audio_unit::{AudioUnit, Element, SampleFormat, Scope, StreamFormat};
use coreaudio::sys::kAudioUnitProperty_StreamFormat;

use uuid::Uuid;

use crate::engine_state::AudioEngineState;
use crate::rt::AudioRing;

/// Monitoring hop (render callback → headphone callback): ~170 ms at 48 kHz,
/// enough to absorb scheduling jitter between the two devices.
const MONITOR_RING_CAPACITY: usize = 8192;

// ────────────────────────────────────────────────────────────────────────────
// Playback — shared between the command thread and two audio callbacks
// ────────────────────────────────────────────────────────────────────────────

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
}

impl Playback {
    pub fn new(samples: &[f32]) -> Self {
        Self {
            clip: AudioRing::filled_with(samples),
            monitor: AudioRing::new(MONITOR_RING_CAPACITY),
            clip_done: AtomicBool::new(false),
        }
    }

    /// Render callback: fill `out` with the next stretch of the clip,
    /// padding a short final block with silence. Returns `false`, leaving
    /// `out` untouched, once the clip is exhausted. Real-time safe.
    #[inline]
    pub fn next_block(&self, out: &mut [f32]) -> bool {
        let n = self.clip.pop(out);
        if n == 0 {
            self.clip_done.store(true, Ordering::Release);
            return false;
        }
        out[n..].fill(0.0);
        true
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

        let playback = Arc::new(Playback::new(&samples));
        let unit = open_headphone_unit(output_device_uid, engine_sr, playback.clone())?;

        engine_state.set_playback(playback.clone());
        self.playback = Some(ActivePlayback { unit, playback });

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
    /// ended: the clip played out, or the engine stopped (or never ran) so
    /// nothing is rendering it.
    pub fn poll_playback(
        &mut self,
        engine_state: &AudioEngineState,
        engine_running: bool,
    ) -> bool {
        let Some(active) = &self.playback else {
            return false;
        };
        let rendering = engine_running && engine_state.is_playback_set();
        if rendering && !active.playback.is_finished() {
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

    unit.set_render_callback(move |args: OutputArgs| {
        let num_frames = args.num_frames;
        let mut data = args.data;

        for channel in data.channels_mut() {
            let out = &mut channel[..num_frames];
            let read = playback.monitor().pop(out);
            // Zero any unfilled frames (ring underrun)
            out[read..].fill(0.0);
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
        let pb = Playback::new(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        let mut block = [9.0f32; 3];

        assert!(pb.next_block(&mut block));
        assert_eq!(block, [1.0, 2.0, 3.0]);
        assert!(pb.next_block(&mut block));
        assert_eq!(block, [4.0, 5.0, 0.0], "short final block is padded with silence");
        assert!(!pb.is_finished(), "end not yet observed");

        block = [9.0; 3];
        assert!(!pb.next_block(&mut block), "no looping");
        assert_eq!(block, [9.0; 3], "exhausted clip leaves the buffer alone");
        assert!(pb.is_finished());
    }

    #[test]
    fn playback_is_not_finished_until_the_monitor_drains() {
        let pb = Playback::new(&[1.0]);
        let mut block = [0.0f32; 4];
        assert!(pb.next_block(&mut block));
        pb.monitor().push(&block);
        assert!(!pb.next_block(&mut block));
        assert!(!pb.is_finished(), "headphones still have samples to play");

        let mut out = [0.0f32; 4];
        pb.monitor().pop(&mut out);
        assert!(pb.is_finished());
    }
}
