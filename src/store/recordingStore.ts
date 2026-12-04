import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";

/** Longest take the backend buffer holds; recording stops on its own here. */
export const MAX_RECORDING_SECONDS = 30;

/** How often the recording timer and the playback status are refreshed. */
const RECORDING_TICK_MS = 250;
export const PLAYBACK_POLL_MS = 250;

// ── Types ──────────────────────────────────────────────────────────────────

interface RecordingState {
  isRecording: boolean;
  recordingId: string | null;
  /** Elapsed recording time in whole seconds, capped at the take's limit */
  recordingDuration: number;
  isPlaying: boolean;
  /** Selected headphone device for playback */
  playbackDeviceId: string | null;
  /** Last record/playback failure, shown until the next action */
  error: string | null;

  // Internal
  _timerInterval: ReturnType<typeof setInterval> | null;
  _playbackPoll: ReturnType<typeof setInterval> | null;
}

interface RecordingActions {
  startRecording: (maxSeconds?: number) => Promise<void>;
  stopRecording: () => Promise<void>;
  playRecording: () => Promise<void>;
  stopPlayback: () => Promise<void>;
  deleteRecording: () => Promise<void>;
  setPlaybackDevice: (uid: string) => void;
  cleanup: () => void;
}

// ── Store ──────────────────────────────────────────────────────────────────

export const useRecordingStore = create<RecordingState & RecordingActions>(
  (set, get) => {
    const clearTimer = () => {
      const { _timerInterval } = get();
      if (_timerInterval !== null) clearInterval(_timerInterval);
      set({ _timerInterval: null });
    };

    const clearPlaybackPoll = () => {
      const { _playbackPoll } = get();
      if (_playbackPoll !== null) clearInterval(_playbackPoll);
      set({ _playbackPoll: null });
    };

    const fail = (action: string, err: unknown) => {
      console.error(`[Klaar] ${action} failed:`, err);
      set({ error: String(err) });
    };

    return {
      // ── Initial state ──────────────────────────────────────────────────
      isRecording: false,
      recordingId: null,
      recordingDuration: 0,
      isPlaying: false,
      playbackDeviceId: null,
      error: null,
      _timerInterval: null,
      _playbackPoll: null,

      // ── Actions ────────────────────────────────────────────────────────

      startRecording: async (maxSeconds = MAX_RECORDING_SECONDS) => {
        set({ error: null });
        try {
          await invoke("start_recording", { maxSeconds });
        } catch (err) {
          fail("start_recording", err);
          return;
        }

        // Derive elapsed time from the clock rather than counting ticks, and
        // stop at the limit: the backend keeps nothing past it.
        const startedAt = Date.now();
        const interval = setInterval(() => {
          const elapsed = Math.min(
            maxSeconds,
            Math.floor((Date.now() - startedAt) / 1000),
          );
          set({ recordingDuration: elapsed });
          if (elapsed >= maxSeconds) void get().stopRecording();
        }, RECORDING_TICK_MS);

        set({
          isRecording: true,
          recordingDuration: 0,
          recordingId: null,
          _timerInterval: interval,
        });
      },

      stopRecording: async () => {
        // The limit timer and the Stop button can both get here.
        if (!get().isRecording) return;
        clearTimer();
        set({ isRecording: false });

        try {
          const id = await invoke<string>("stop_recording");
          set({ recordingId: id });
        } catch (err) {
          fail("stop_recording", err);
        }
      },

      playRecording: async () => {
        const { recordingId, playbackDeviceId } = get();
        if (!recordingId) {
          console.warn("[Klaar] No recording to play");
          return;
        }
        if (!playbackDeviceId) {
          console.warn("[Klaar] No playback device selected");
          return;
        }

        set({ error: null });
        clearPlaybackPoll();
        try {
          await invoke("play_recording", {
            recordingId,
            outputDeviceUid: playbackDeviceId,
          });
        } catch (err) {
          set({ isPlaying: false });
          fail("play_recording", err);
          return;
        }

        // The clip loops until Stop. Poll anyway: the backend ends playback
        // by itself if the engine stops or the headphones stop taking audio.
        const poll = setInterval(() => {
          invoke<boolean>("poll_playback")
            .then((playing) => {
              // Ignore answers that belong to an earlier playback.
              if (!playing && get()._playbackPoll === poll) {
                clearPlaybackPoll();
                set({ isPlaying: false });
              }
            })
            .catch((err: unknown) => {
              console.error("[Klaar] poll_playback failed:", err);
            });
        }, PLAYBACK_POLL_MS);
        set({ isPlaying: true, _playbackPoll: poll });
      },

      stopPlayback: async () => {
        try {
          await invoke("stop_playback");
        } catch (err) {
          fail("stop_playback", err);
          return;
        }
        clearPlaybackPoll();
        set({ isPlaying: false });
      },

      deleteRecording: async () => {
        const { recordingId } = get();
        if (!recordingId) return;
        try {
          await invoke("delete_recording", { recordingId });
          set({ recordingId: null, recordingDuration: 0 });
        } catch (err) {
          fail("delete_recording", err);
        }
      },

      setPlaybackDevice: (uid: string) => {
        set({ playbackDeviceId: uid });
      },

      cleanup: () => {
        clearTimer();
        clearPlaybackPoll();
      },
    };
  },
);
