import { vi, beforeEach, afterEach, type MockInstance } from "vitest";

// Mock Tauri IPC and event API before store import
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

import type { MeterData } from "@/generated/ipc/MeterData";
import { useEngineStore, _resetSmoothingForTest, _isMeterPollingForTest } from "./engineStore";
import { invoke } from "@tauri-apps/api/core";

// ── Meter polling ─────────────────────────────────────────────────────────────

describe("engineStore.startMeterPolling", () => {
  beforeEach(() => {
    // Stub RAF/CAF so the poll callback never actually fires during tests
    vi.stubGlobal("requestAnimationFrame", vi.fn().mockReturnValue(42));
    vi.stubGlobal("cancelAnimationFrame", vi.fn());
    // Reset polling state
    useEngineStore.getState().stopMeterPolling();
    vi.mocked(cancelAnimationFrame).mockClear();
  });

  afterEach(() => {
    // Clean up any lingering polling state while CAF is still stubbed
    useEngineStore.getState().stopMeterPolling();
    vi.unstubAllGlobals();
  });

  it("starts a single RAF loop on first call", () => {
    useEngineStore.getState().startMeterPolling();
    expect(requestAnimationFrame).toHaveBeenCalledTimes(1);
    expect(_isMeterPollingForTest()).toBe(true);
  });

  it("second call is a no-op when polling is already active", () => {
    useEngineStore.getState().startMeterPolling();
    useEngineStore.getState().startMeterPolling();
    // requestAnimationFrame should still have been called only once
    expect(requestAnimationFrame).toHaveBeenCalledTimes(1);
  });

  it("stopMeterPolling cancels the RAF and clears the ID", () => {
    useEngineStore.getState().startMeterPolling();
    useEngineStore.getState().stopMeterPolling();
    expect(cancelAnimationFrame).toHaveBeenCalledWith(42);
    expect(_isMeterPollingForTest()).toBe(false);
  });

  it("can restart after stop", () => {
    useEngineStore.getState().startMeterPolling();
    useEngineStore.getState().stopMeterPolling();
    useEngineStore.getState().startMeterPolling();
    expect(requestAnimationFrame).toHaveBeenCalledTimes(2);
  });
});

// ── setProcessingEnabled ──────────────────────────────────────────────────────

describe("engineStore.setProcessingEnabled", () => {
  beforeEach(() => {
    useEngineStore.setState({ processingEnabled: true, engineError: null });
    vi.clearAllMocks();
    vi.mocked(invoke).mockResolvedValue(undefined);
  });

  it("optimistically updates processingEnabled before IPC resolves", async () => {
    let resolve!: () => void;
    vi.mocked(invoke).mockReturnValueOnce(new Promise<void>((r) => { resolve = r; }));

    const promise = useEngineStore.getState().setProcessingEnabled(false);
    expect(useEngineStore.getState().processingEnabled).toBe(false);

    resolve();
    await promise;
    expect(useEngineStore.getState().processingEnabled).toBe(false);
  });

  it("rolls back and sets engineError on IPC rejection", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("engine not started"));

    await useEngineStore.getState().setProcessingEnabled(false);

    expect(useEngineStore.getState().processingEnabled).toBe(true);
    expect(useEngineStore.getState().engineError).not.toBeNull();
    expect(useEngineStore.getState().engineError?.type).toBe("generic");
  });
});

// Silence console.error for this suite — fetchMeters logs IPC errors which
// would produce noise when the mock returns an unexpected value.
let consoleErrorSpy: MockInstance;

// ── Meter smoothing (attack / decay) ─────────────────────────────────────────

/** Minimal valid meter payload matching the MeterData shape expected by fetchMeters. */
const silenceMeterData = {
  inputLevel: -96,
  outputLevel: -96,
  gateReduction: 0,
  deEsserReduction: 0,
  deEsserSidechainDb: -96,
  compressorReduction: 0,
  limiterReduction: 0,
};

describe("engineStore meter smoothing", () => {
  beforeEach(() => {
    // Reset module-level smoothing state to -96 silence so each test is independent
    _resetSmoothingForTest();
    useEngineStore.getState().stopMeterPolling();
    vi.clearAllMocks();
    // Return valid meter data for get_meters; undefined for everything else.
    vi.mocked(invoke).mockImplementation((cmd) => {
      if (cmd === "get_meters") return Promise.resolve(silenceMeterData);
      return Promise.resolve(undefined);
    });
    consoleErrorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(() => {
    useEngineStore.getState().stopMeterPolling();
    vi.unstubAllGlobals();
    consoleErrorSpy.mockRestore();
  });

  it("level meter: instant attack — smoothed snaps to louder raw value in one tick", () => {
    // Pre-condition: smoothed starts at -96 (silence). Raw becomes -20 (loud signal).
    // Expected: attack path fires → smoothedMeters.inputLevel === -20 after one poll tick.
    useEngineStore.setState({
      meters: {
        inputLevel: -20,
        outputLevel: -96,
        gateReduction: 0,
        deEsserReduction: 0,
        deEsserSidechainDb: -96,
        compressorReduction: 0,
        limiterReduction: 0,
      },
    });

    // Make RAF call the callback exactly once, then stop to avoid infinite recursion
    let ticked = false;
    vi.stubGlobal(
      "requestAnimationFrame",
      vi.fn().mockImplementation((cb: FrameRequestCallback) => {
        if (!ticked) {
          ticked = true;
          cb(0);
        }
        return 42;
      }),
    );
    vi.stubGlobal("cancelAnimationFrame", vi.fn());

    useEngineStore.getState().startMeterPolling();

    expect(useEngineStore.getState().smoothedMeters.inputLevel).toBe(-20);
  });

  it("level meter: slow decay — smoothed interpolates toward softer raw value in one tick", () => {
    // Pre-condition: set smoothing state to -20 (loud). Raw becomes -60 (softer).
    // Expected: decay path fires → smoothedMeters.inputLevel is between -20 and -60 (not snapped).
    _resetSmoothingForTest();
    // Bring _smoothed to -20 by running one attack tick first
    useEngineStore.setState({
      meters: {
        inputLevel: -20,
        outputLevel: -96,
        gateReduction: 0,
        deEsserReduction: 0,
        deEsserSidechainDb: -96,
        compressorReduction: 0,
        limiterReduction: 0,
      },
    });
    {
      let ticked = false;
      vi.stubGlobal(
        "requestAnimationFrame",
        vi.fn().mockImplementation((cb: FrameRequestCallback) => {
          if (!ticked) { ticked = true; cb(0); }
          return 42;
        }),
      );
      vi.stubGlobal("cancelAnimationFrame", vi.fn());
      useEngineStore.getState().startMeterPolling();
      useEngineStore.getState().stopMeterPolling();
      vi.unstubAllGlobals();
    }

    // Now _smoothed.inputLevel === -20. Set raw to -60 (softer) and run one more tick.
    useEngineStore.setState({
      meters: {
        inputLevel: -60,
        outputLevel: -96,
        gateReduction: 0,
        deEsserReduction: 0,
        deEsserSidechainDb: -96,
        compressorReduction: 0,
        limiterReduction: 0,
      },
    });

    let ticked = false;
    vi.stubGlobal(
      "requestAnimationFrame",
      vi.fn().mockImplementation((cb: FrameRequestCallback) => {
        if (!ticked) { ticked = true; cb(0); }
        return 42;
      }),
    );
    vi.stubGlobal("cancelAnimationFrame", vi.fn());

    useEngineStore.getState().startMeterPolling();

    const smoothed = useEngineStore.getState().smoothedMeters.inputLevel;
    // Decay: value should be between prev (-20) and raw (-60), exclusive
    expect(smoothed).toBeLessThan(-20);
    expect(smoothed).toBeGreaterThan(-60);
  });
});

// ── Time-based ballistics and change-only publishing ─────────────────────────

/** RAF stub whose frames the test fires explicitly with chosen timestamps. */
function installManualRaf() {
  let queue: FrameRequestCallback[] = [];
  let nextId = 1;
  vi.stubGlobal(
    "requestAnimationFrame",
    vi.fn((cb: FrameRequestCallback) => {
      queue.push(cb);
      return nextId++;
    }),
  );
  vi.stubGlobal(
    "cancelAnimationFrame",
    vi.fn(() => {
      queue = [];
    }),
  );
  return {
    frame(ts: number) {
      const q = queue;
      queue = [];
      for (const cb of q) cb(ts);
    },
  };
}

const flushIpc = () => new Promise<void>((r) => setTimeout(r, 0));

describe("engineStore meter ballistics", () => {
  let raw: MeterData;

  beforeEach(() => {
    _resetSmoothingForTest();
    useEngineStore.getState().stopMeterPolling();
    vi.clearAllMocks();
    raw = { ...silenceMeterData };
    useEngineStore.setState({
      meters: { ...silenceMeterData },
      smoothedMeters: { ...silenceMeterData },
      peakMeters: { ...silenceMeterData },
    });
    vi.mocked(invoke).mockImplementation((cmd) =>
      Promise.resolve(cmd === "get_meters" ? { ...raw } : undefined),
    );
    consoleErrorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(() => {
    useEngineStore.getState().stopMeterPolling();
    vi.unstubAllGlobals();
    consoleErrorSpy.mockRestore();
  });

  /** Attack to -20 dBFS at t=0, then drop the raw level to -60 dBFS. */
  async function loudThenQuiet(raf: ReturnType<typeof installManualRaf>) {
    raw = { ...silenceMeterData, inputLevel: -20 };
    useEngineStore.getState().startMeterPolling();
    raf.frame(0);
    await flushIpc();
    raf.frame(1);
    expect(useEngineStore.getState().smoothedMeters.inputLevel).toBe(-20);
    raw = { ...silenceMeterData, inputLevel: -60 };
    useEngineStore.setState({ meters: { ...raw } });
  }

  it("release decay depends on elapsed time, not frame count", async () => {
    // 60 Hz: one 16 ms frame.
    let raf = installManualRaf();
    await loudThenQuiet(raf);
    raf.frame(17);
    const at60Hz = useEngineStore.getState().smoothedMeters.inputLevel;
    useEngineStore.getState().stopMeterPolling();

    // 120 Hz: two 8 ms frames covering the same 16 ms.
    _resetSmoothingForTest();
    raf = installManualRaf();
    await loudThenQuiet(raf);
    raf.frame(9);
    raf.frame(17);
    const at120Hz = useEngineStore.getState().smoothedMeters.inputLevel;

    expect(at60Hz).toBeLessThan(-20);
    expect(at120Hz).toBeCloseTo(at60Hz, 6);
  });

  it("holds the peak for ~1.5 s of wall-clock time, then lets it fall", async () => {
    const raf = installManualRaf();
    await loudThenQuiet(raf);
    // 120 Hz frames for 1.4 s — the peak must still be held.
    let t = 1;
    while (t < 1400) {
      t += 1000 / 120;
      raf.frame(t);
    }
    expect(useEngineStore.getState().peakMeters.inputLevel).toBe(-20);
    // Past the hold time it falls (12 dB/s).
    raf.frame(1700);
    raf.frame(1800);
    const peak = useEngineStore.getState().peakMeters.inputLevel;
    expect(peak).toBeLessThan(-20);
    expect(peak).toBeGreaterThan(-24);
  });

  it("throttles get_meters to ~20 Hz regardless of frame rate", async () => {
    const raf = installManualRaf();
    useEngineStore.getState().startMeterPolling();
    // 1 s of 120 Hz frames, letting each IPC promise settle.
    for (let i = 0; i <= 120; i++) {
      raf.frame((i * 1000) / 120);
      await flushIpc();
    }
    const calls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "get_meters");
    expect(calls.length).toBeGreaterThanOrEqual(18);
    expect(calls.length).toBeLessThanOrEqual(21);
  });

  it("does not issue overlapping get_meters calls while one is in flight", () => {
    const raf = installManualRaf();
    vi.mocked(invoke).mockImplementation(() => new Promise(() => {}));
    useEngineStore.getState().startMeterPolling();
    for (let i = 0; i < 30; i++) raf.frame(i * 100);
    expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);
  });

  it("settles silence within seconds once meters fall below what they display", async () => {
    const raf = installManualRaf();
    raw = { ...silenceMeterData, inputLevel: -20, gateReduction: -20 };
    useEngineStore.setState({ meters: { ...raw } });
    useEngineStore.getState().startMeterPolling();
    raf.frame(0);
    raw = { ...silenceMeterData };
    useEngineStore.setState({ meters: { ...raw } });

    // 9 s of 60 Hz frames: release, hold and peak fall are all visible
    // for well under that, but an exact 0.01 dB settle would take ~13 s.
    let t = 0;
    while (t < 9000) {
      t += 1000 / 60;
      raf.frame(t);
      if (Math.round(t) % 50 === 0) await flushIpc();
    }
    await flushIpc();
    const { smoothedMeters, peakMeters } = useEngineStore.getState();
    expect(smoothedMeters).toEqual(silenceMeterData);
    expect(peakMeters).toEqual(silenceMeterData);

    let notifications = 0;
    const unsubscribe = useEngineStore.subscribe(() => {
      notifications++;
    });
    for (let i = 0; i < 60; i++) {
      t += 1000 / 60;
      raf.frame(t);
      await flushIpc();
    }
    unsubscribe();
    expect(notifications).toBe(0);
  });

  it("stops publishing store updates once the meters settle", async () => {
    const raf = installManualRaf();
    await loudThenQuiet(raf);
    // Let release, hold and peak fall play out completely.
    for (let t = 100; t <= 20_000; t += 100) raf.frame(t);
    expect(useEngineStore.getState().smoothedMeters.inputLevel).toBe(-60);

    let notifications = 0;
    const unsubscribe = useEngineStore.subscribe(() => {
      notifications++;
    });
    for (let t = 20_016; t <= 21_000; t += 16) {
      raf.frame(t);
      await flushIpc();
    }
    unsubscribe();
    expect(notifications).toBe(0);
  });
});
