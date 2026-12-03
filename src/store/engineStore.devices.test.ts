import { vi, beforeEach } from "vitest";

const handlers = new Map<string, () => void>();

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((event: string, handler: () => void) => {
    handlers.set(event, handler);
    return Promise.resolve(() => {});
  }),
}));

import { invoke } from "@tauri-apps/api/core";
import type { AudioDevice } from "@/generated/ipc/AudioDevice";
import { useEngineStore } from "./engineStore";

const usbMic: AudioDevice = { id: "usb-mic", name: "USB Mic", sampleRate: 48000, channels: 1 };
const driver: AudioDevice = { id: "klaar", name: "Klaar", sampleRate: 48000, channels: 2 };

type Responder = () => unknown;

/** A responder result that makes the command fail with `value`. */
class Rejection {
  constructor(readonly value: unknown) {}
}

function mockBackend(responders: Record<string, Responder>) {
  vi.mocked(invoke).mockImplementation((cmd: string) => {
    const respond = responders[cmd];
    if (!respond) return Promise.resolve(undefined);
    const result = respond();
    if (result instanceof Rejection) {
      // Tauri rejects with the command's serialised error value as-is,
      // which for a typed Rust error is a plain object, not an Error.
      // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
      return Promise.reject(result.value);
    }
    return Promise.resolve(result);
  });
}

/** Run the devices-changed handler and wait for its async work. */
async function fireDevicesChanged() {
  handlers.get("audio://devices-changed")?.();
  await vi.waitFor(() => {
    expect(vi.mocked(invoke).mock.calls.some(([c]) => c === "list_input_devices")).toBe(true);
  });
  // Let the reconnect (if any) settle.
  await new Promise((r) => setTimeout(r, 0));
  await new Promise((r) => setTimeout(r, 0));
}

function invokedCommands(): string[] {
  return vi.mocked(invoke).mock.calls.map(([c]) => c);
}

describe("engineStore device selection and reconnect", () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.spyOn(console, "debug").mockImplementation(() => {});
    handlers.clear();
    useEngineStore.setState({
      inputDevices: [],
      outputDevices: [],
      selectedInputUid: null,
      isStreaming: false,
      engineError: null,
    });
    mockBackend({ get_mute_state: () => false });
    await useEngineStore.getState().initEventListeners();
    vi.clearAllMocks();
  });

  it("keeps the backend's selection when set_input_device fails after saving it", async () => {
    useEngineStore.setState({ selectedInputUid: "old-mic" });
    mockBackend({
      set_input_device: () =>
        new Rejection({ kind: "sample_rate_mismatch", message: "input 44100 Hz ≠ output 48000 Hz" }),
      get_settings: () => ({ inputDeviceId: "usb-mic" }),
    });

    await useEngineStore.getState().selectInputDevice("usb-mic");

    const s = useEngineStore.getState();
    expect(s.selectedInputUid).toBe("usb-mic");
    expect(s.isStreaming).toBe(false);
    expect(s.engineError).toEqual({
      type: "sample_rate_mismatch",
      message: "input 44100 Hz ≠ output 48000 Hz",
    });
  });

  it("keeps the previous selection when the backend rejects the device", async () => {
    useEngineStore.setState({ selectedInputUid: "old-mic" });
    mockBackend({
      set_input_device: () =>
        new Rejection({ kind: "generic", message: "Device 'gone' not found" }),
      get_settings: () => ({ inputDeviceId: "old-mic" }),
    });

    await useEngineStore.getState().selectInputDevice("gone");

    expect(useEngineStore.getState().selectedInputUid).toBe("old-mic");
  });

  it("disconnect event updates the UI without calling back into the backend", () => {
    useEngineStore.setState({ selectedInputUid: "usb-mic", isStreaming: true });
    handlers.get("audio://device-disconnected")?.();
    const s = useEngineStore.getState();
    expect(s.isStreaming).toBe(false);
    expect(s.engineError).toEqual({ type: "device_disconnected" });
    expect(invokedCommands()).toEqual([]);
  });

  it("reconnects once the saved mic appears after a too-early autostart", async () => {
    // State after restore_session found the saved mic missing.
    useEngineStore.setState({
      selectedInputUid: "usb-mic",
      isStreaming: false,
      engineError: { type: "device_disconnected" },
    });
    mockBackend({
      list_input_devices: () => [usbMic],
      list_output_devices: () => [driver],
      set_input_device: () => true,
    });

    await fireDevicesChanged();

    expect(vi.mocked(invoke)).toHaveBeenCalledWith("set_input_device", { uid: "usb-mic" });
    const s = useEngineStore.getState();
    expect(s.isStreaming).toBe(true);
    expect(s.engineError).toBeNull();
  });

  it("does not try to reconnect while the saved mic is still absent", async () => {
    useEngineStore.setState({ selectedInputUid: "usb-mic", isStreaming: false });
    mockBackend({
      list_input_devices: () => [],
      list_output_devices: () => [driver],
    });

    await fireDevicesChanged();

    expect(invokedCommands()).not.toContain("set_input_device");
  });

  it("does not reconnect while streaming", async () => {
    useEngineStore.setState({ selectedInputUid: "usb-mic", isStreaming: true });
    mockBackend({
      list_input_devices: () => [usbMic],
      list_output_devices: () => [driver],
    });

    await fireDevicesChanged();

    expect(invokedCommands()).not.toContain("set_input_device");
  });
});
