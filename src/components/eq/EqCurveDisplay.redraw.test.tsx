import { vi } from "vitest";
import { act, render } from "@testing-library/react";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

import { EqCurveDisplay } from "./EqCurveDisplay";
import type { EqBand } from "@/store/dspStore";

const BANDS: EqBand[] = Array.from({ length: 8 }, (_, i) => ({
  enabled: true,
  filterType: "bell",
  frequency: 100 * (i + 1),
  gain: 0,
  q: 1,
}));

/** A 2D context that accepts every call and counts full repaints. */
function fakeContext() {
  const counts = { paints: 0 };
  const props: Record<string | symbol, unknown> = { fillStyle: "#000000" };
  const noop = () => gradient;
  const gradient = { addColorStop: () => {} };
  const ctx = new Proxy(props, {
    get(target, key) {
      // A full-canvas clear starts each paint; the 1×1 clears belong to
      // the colour-parsing scratch canvas.
      if (key === "clearRect") {
        return (_x: number, _y: number, w: number) => {
          if (w > 1) counts.paints++;
        };
      }
      if (key === "getImageData") return () => ({ data: [0, 0, 0, 0] });
      if (key in target) return target[key];
      return noop;
    },
    set(target, key, value) {
      target[key] = value;
      return true;
    },
  });
  return { ctx, counts };
}

describe("EqCurveDisplay repainting", () => {
  let frames: FrameRequestCallback[];
  let now: number;
  let counts: { paints: number };
  let spectrum: number[];

  const frame = async () => {
    now += 1000 / 60;
    const q = frames;
    frames = [];
    for (const cb of q) cb(now);
    // Let the get_spectrum promise settle.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  };

  beforeEach(() => {
    frames = [];
    now = 1000;
    spectrum = new Array<number>(256).fill(-80);
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb);
      return frames.length;
    });
    vi.stubGlobal("cancelAnimationFrame", () => {
      frames = [];
    });
    // jsdom has no Path2D; the fake context ignores paths anyway.
    vi.stubGlobal(
      "Path2D",
      function Path2D() {
        return new Proxy({}, { get: () => () => {} });
      },
    );
    const fake = fakeContext();
    counts = fake.counts;
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
      fake.ctx as unknown as CanvasRenderingContext2D,
    );
    invokeMock.mockImplementation((cmd: string) =>
      Promise.resolve(cmd === "get_spectrum" ? { bins: [...spectrum] } : undefined),
    );
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("paints once, then only when the spectrum or bands change", async () => {
    const { rerender } = render(<EqCurveDisplay bands={BANDS} />);
    await frame();
    expect(counts.paints).toBe(1);

    // Unchanged spectrum (silence) for a second of frames: no repaints.
    for (let i = 0; i < 60; i++) await frame();
    expect(counts.paints).toBe(1);

    // New spectrum data → exactly one repaint on the next frame.
    spectrum = spectrum.map((_, i) => -40 - (i % 10));
    for (let i = 0; i < 3; i++) await frame();
    expect(counts.paints).toBe(2);

    // Band change → repaint.
    rerender(<EqCurveDisplay bands={BANDS.map((b, i) => (i === 0 ? { ...b, gain: 6 } : b))} />);
    await frame();
    expect(counts.paints).toBe(3);
  });
});
