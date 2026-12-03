import { vi, beforeEach } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

import { invoke } from "@tauri-apps/api/core";
import type { AllDspParams } from "@/generated/ipc/AllDspParams";
import type { RestoreSessionResult } from "@/generated/ipc/RestoreSessionResult";
import { useProfileStore } from "./profileStore";
import { useEngineStore } from "./engineStore";
import { useDspStore, DEFAULT_DSP_STATE, type DspState } from "./dspStore";

function restoreResult(overrides: Partial<RestoreSessionResult> = {}): RestoreSessionResult {
  return {
    settings: {
      inputDeviceId: "usb-mic",
      activeProfileId: null,
      autoLaunch: false,
      processingEnabled: true,
      launchAgentArgsVersion: 0,
    },
    loadedProfileParams: null,
    warnings: [],
    engineStarted: true,
    engineStartError: null,
    inputDeviceMissing: false,
    ...overrides,
  };
}

function mockRestore(result: RestoreSessionResult) {
  vi.mocked(invoke).mockImplementation((cmd: string) => {
    switch (cmd) {
      case "restore_session":
        return Promise.resolve(result);
      case "list_profiles":
        return Promise.resolve([]);
      default:
        return Promise.resolve(undefined);
    }
  });
}

describe("profileStore.restoreSession", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    useEngineStore.setState({
      selectedInputUid: null,
      isStreaming: false,
      engineError: null,
    });
  });

  it("marks streaming only when the backend says the engine started", async () => {
    mockRestore(restoreResult({ engineStarted: true }));
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().isStreaming).toBe(true);
    expect(useEngineStore.getState().selectedInputUid).toBe("usb-mic");
    expect(useEngineStore.getState().engineError).toBeNull();
  });

  it("does not claim streaming when the engine was deliberately not started", async () => {
    // Reboot pending: a saved input, no warning, but no engine either.
    mockRestore(restoreResult({ engineStarted: false }));
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().isStreaming).toBe(false);
    expect(useEngineStore.getState().selectedInputUid).toBe("usb-mic");
    expect(useEngineStore.getState().engineError).toBeNull();
  });

  it("keeps a saved mic that is not connected yet and shows it as disconnected", async () => {
    mockRestore(
      restoreResult({
        engineStarted: false,
        inputDeviceMissing: true,
        warnings: ["Saved input device 'usb-mic' is not connected; it will be used when it reappears"],
      }),
    );
    await useProfileStore.getState().restoreSession();
    const engine = useEngineStore.getState();
    expect(engine.isStreaming).toBe(false);
    expect(engine.selectedInputUid).toBe("usb-mic");
    expect(engine.engineError).toEqual({ type: "device_disconnected" });
  });

  it("does not hide an existing driver_missing error behind the missing mic", async () => {
    useEngineStore.setState({ engineError: { type: "driver_missing" } });
    mockRestore(restoreResult({ engineStarted: false, inputDeviceMissing: true }));
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().engineError).toEqual({ type: "driver_missing" });
  });

  it("maps an engine-start failure to an engine error", async () => {
    mockRestore(
      restoreResult({
        engineStarted: false,
        engineStartError: { kind: "microphone_permission_denied_persistent" },
        warnings: ["Failed to start audio engine: microphone_permission_denied_persistent"],
      }),
    );
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().isStreaming).toBe(false);
    expect(useEngineStore.getState().engineError).toEqual({
      type: "microphone_permission_denied_persistent",
    });
  });

  it("surfaces a generic engine-start failure with its message", async () => {
    mockRestore(
      restoreResult({
        engineStarted: false,
        engineStartError: { kind: "generic", message: "start input AudioUnit: -10851" },
      }),
    );
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().engineError).toEqual({
      type: "generic",
      message: "start input AudioUnit: -10851",
    });
  });

  it("does not read engine errors out of warning text", async () => {
    mockRestore(
      restoreResult({
        engineStarted: false,
        warnings: ["Saved profile 'driver_missing' not found, using defaults"],
      }),
    );
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().engineError).toBeNull();
  });

  it("clears the selection when no input is saved", async () => {
    useEngineStore.setState({ selectedInputUid: "stale" });
    mockRestore(
      restoreResult({
        engineStarted: false,
        settings: { ...restoreResult().settings, inputDeviceId: null },
      }),
    );
    await useProfileStore.getState().restoreSession();
    expect(useEngineStore.getState().selectedInputUid).toBeNull();
    expect(useEngineStore.getState().isStreaming).toBe(false);
  });
});

describe("profileStore.loadProfile", () => {
  const loaded: AllDspParams = {
    noiseGate: { threshold: -45, attack: 2, release: 150, range: -30, bypassed: false },
    eq: {
      bands: [
        { enabled: true, filterType: "highPass48", frequency: 90, gain: 0, q: 0.707 },
        { enabled: false, filterType: "lowShelf", frequency: 200, gain: -3, q: 1 },
      ],
      bypassed: true,
    },
    deEsser: { frequency: 7000, threshold: -25, ratio: 5, attackMs: 0.5, releaseMs: 80, bypassed: false },
    compressor: { threshold: -20, ratio: 3, attack: 8, release: 120, makeupGain: 4, bypassed: true },
    limiter: { ceiling: -1.5, release: 40, bypassed: false },
  };

  beforeEach(() => {
    vi.clearAllMocks();
    useDspStore.getState().bulkSetState(structuredClone(DEFAULT_DSP_STATE));
  });

  it("puts the loaded profile in the DSP store, with the de-esser times under their set_param names", async () => {
    vi.mocked(invoke).mockImplementation((cmd: string) =>
      Promise.resolve(cmd === "load_profile" ? loaded : undefined),
    );
    await useProfileStore.getState().loadProfile("p1");

    const { noiseGate, eq, deEsser, compressor, limiter } = useDspStore.getState();
    const expected: DspState = {
      ...loaded,
      deEsser: { frequency: 7000, threshold: -25, ratio: 5, attack: 0.5, release: 80, bypassed: false },
    };
    expect({ noiseGate, eq, deEsser, compressor, limiter }).toEqual(expected);
  });
});
