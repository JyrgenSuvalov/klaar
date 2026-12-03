import { act, render } from "@testing-library/react";
import { afterEach, vi } from "vitest";
import { EqCurveDisplay } from "./EqCurveDisplay";
import type { EqBand } from "@/store/dspStore";
import { useEngineStore } from "@/store/engineStore";
import * as eqMath from "@/lib/eqMath";

const FILLER_BANDS: EqBand[] = Array.from({ length: 8 }, (_, i) => ({
  enabled: false,
  filterType: "bell",
  frequency: 100 * (i + 1),
  gain: 0,
  q: 1,
}));

describe("EqCurveDisplay accessibility", () => {
  it("canvas is exposed as role=img with descriptive aria-label and is not in tab order", () => {
    const { container } = render(<EqCurveDisplay bands={FILLER_BANDS} />);
    const canvas = container.querySelector("canvas")!;
    expect(canvas.getAttribute("role")).toBe("img");
    expect(canvas.getAttribute("aria-label")).toBe(
      "EQ frequency response and live spectrum overlay. Use the band controls below to adjust frequency, gain, and Q via keyboard.",
    );
    expect(canvas.getAttribute("tabindex")).toBe("-1");
  });
});

describe("EqCurveDisplay sample rate", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    useEngineStore.setState({ inputDevices: [], selectedInputUid: null });
  });

  it("evaluates the curve at the selected input device's rate and follows changes", () => {
    const spy = vi.spyOn(eqMath, "combinedMagnitudeResponse");
    useEngineStore.setState({
      inputDevices: [{ id: "usb", name: "USB Interface", sampleRate: 44100, channels: 2 }],
      selectedInputUid: "usb",
    });

    render(<EqCurveDisplay bands={FILLER_BANDS} />);
    expect(spy).toHaveBeenLastCalledWith(FILLER_BANDS, expect.any(Array), 44100);

    act(() => {
      useEngineStore.setState({
        inputDevices: [{ id: "usb", name: "USB Interface", sampleRate: 48000, channels: 2 }],
      });
    });
    expect(spy).toHaveBeenLastCalledWith(FILLER_BANDS, expect.any(Array), 48000);
  });
});
