import { vi, describe, it, expect, beforeEach, afterEach } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";
import { PLAYBACK_POLL_MS, useRecordingStore } from "./recordingStore";

const invokeMock = vi.mocked(invoke);
const store = () => useRecordingStore.getState();
const calls = (cmd: string) => invokeMock.mock.calls.filter(([c]) => c === cmd).length;

/** Tauri rejects with the command's `Err(String)` as a bare string. */
// eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
const commandError = (message: string) => Promise.reject(message);

/** Route `invoke` by command name; unlisted commands resolve to undefined. */
function backend(handlers: Record<string, () => Promise<unknown>>) {
  invokeMock.mockImplementation((cmd: string) => handlers[cmd]?.() ?? Promise.resolve(undefined));
}

beforeEach(() => {
  vi.useFakeTimers();
  invokeMock.mockReset();
  backend({});
  vi.spyOn(console, "error").mockImplementation(() => {});
  useRecordingStore.setState({
    isRecording: false,
    recordingId: "rec-1",
    recordingDuration: 0,
    isPlaying: false,
    playbackDeviceId: "headphones",
    error: null,
    _timerInterval: null,
    _playbackPoll: null,
  });
});

afterEach(() => {
  store().cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("recordingStore playback", () => {
  it("surfaces a play failure and does not claim to be playing", async () => {
    backend({ play_recording: () => commandError("Failed to open playback device: boom") });

    await store().playRecording();
    await vi.advanceTimersByTimeAsync(PLAYBACK_POLL_MS * 4);

    expect(store().isPlaying).toBe(false);
    expect(store().error).toBe("Failed to open playback device: boom");
    expect(calls("poll_playback")).toBe(0);
  });

  it("clears isPlaying when the backend reports the clip has ended", async () => {
    let playing = true;
    backend({ poll_playback: () => Promise.resolve(playing) });

    await store().playRecording();
    expect(store().isPlaying).toBe(true);

    await vi.advanceTimersByTimeAsync(PLAYBACK_POLL_MS * 2);
    expect(store().isPlaying).toBe(true);

    playing = false;
    await vi.advanceTimersByTimeAsync(PLAYBACK_POLL_MS);
    expect(store().isPlaying).toBe(false);

    const polls = calls("poll_playback");
    await vi.advanceTimersByTimeAsync(PLAYBACK_POLL_MS * 4);
    expect(calls("poll_playback")).toBe(polls);
  });

  it("ignores a poll answer that belongs to an earlier playback", async () => {
    let answerFirstPoll!: (playing: boolean) => void;
    backend({
      poll_playback: () => new Promise<boolean>((resolve) => (answerFirstPoll = resolve)),
    });

    await store().playRecording();
    await vi.advanceTimersByTimeAsync(PLAYBACK_POLL_MS);
    const stale = answerFirstPoll;

    await store().stopPlayback();
    await store().playRecording();
    stale(false);
    await vi.advanceTimersByTimeAsync(0);

    expect(store().isPlaying).toBe(true);
  });

  it("stop clears isPlaying and stops polling", async () => {
    backend({ poll_playback: () => Promise.resolve(true) });

    await store().playRecording();
    await store().stopPlayback();
    expect(store().isPlaying).toBe(false);

    const polls = calls("poll_playback");
    await vi.advanceTimersByTimeAsync(PLAYBACK_POLL_MS * 4);
    expect(calls("poll_playback")).toBe(polls);
  });
});

describe("recordingStore recording", () => {
  it("caps the timer at the limit and stops recording there", async () => {
    backend({ stop_recording: () => Promise.resolve("rec-2") });

    await store().startRecording(3);
    expect(store().isRecording).toBe(true);

    await vi.advanceTimersByTimeAsync(2_000);
    expect(store().recordingDuration).toBe(2);
    expect(store().isRecording).toBe(true);

    await vi.advanceTimersByTimeAsync(5_000);
    expect(store().recordingDuration).toBe(3);
    expect(store().isRecording).toBe(false);
    expect(store().recordingId).toBe("rec-2");
    expect(calls("stop_recording")).toBe(1);
  });

  it("a manual stop after the automatic one is a no-op", async () => {
    backend({ stop_recording: () => Promise.resolve("rec-2") });

    await store().startRecording(1);
    await vi.advanceTimersByTimeAsync(1_500);
    await store().stopRecording();

    expect(calls("stop_recording")).toBe(1);
    expect(store().error).toBeNull();
  });

  it("surfaces a start failure", async () => {
    backend({ start_recording: () => commandError("Engine is not running — cannot record") });

    await store().startRecording();

    expect(store().isRecording).toBe(false);
    expect(store().error).toBe("Engine is not running — cannot record");
  });
});
