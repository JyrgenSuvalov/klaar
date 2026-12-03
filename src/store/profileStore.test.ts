import { vi, beforeEach } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

import { invoke } from "@tauri-apps/api/core";
import { useProfileStore, type RestoreSessionResult } from "./profileStore";
import { useEngineStore } from "./engineStore";

function restoreResult(overrides: Partial<RestoreSessionResult> = {}): RestoreSessionResult {
  return {
    settings: {
      inputDeviceId: "usb-mic",
      outputDeviceId: null,
      activeProfileId: null,
      autoLaunch: false,
      processingEnabled: true,
      sampleRate: 48000,
      bufferSize: 256,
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
