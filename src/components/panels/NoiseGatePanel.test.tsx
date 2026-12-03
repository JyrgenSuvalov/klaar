import { vi, describe, it, expect, beforeEach } from "vitest";
import { render, fireEvent } from "@testing-library/react";

const invokeMock = vi.fn((..._args: unknown[]) => Promise.resolve(undefined as unknown));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: unknown) => invokeMock(cmd, args),
}));

import { NoiseGatePanel } from "./NoiseGatePanel";
import { useDspStore, DEFAULT_DSP_STATE } from "@/store/dspStore";

beforeEach(() => {
  invokeMock.mockClear();
  useDspStore.setState(structuredClone(DEFAULT_DSP_STATE));
});

describe("NoiseGatePanel", () => {
  it("double-click resets a knob to the starter-profile value from the parameter table", () => {
    useDspStore.setState({ noiseGate: { ...DEFAULT_DSP_STATE.noiseGate, range: -20 } });
    const { getByLabelText } = render(<NoiseGatePanel />);

    fireEvent.doubleClick(getByLabelText("Range"));

    expect(invokeMock).toHaveBeenCalledWith("set_param", {
      effect: "noiseGate",
      param: "range",
      value: -60,
    });
    expect(useDspStore.getState().noiseGate.range).toBe(-60);

    // The threshold resets to the usable -40 dB, not the transparent -80.
    fireEvent.doubleClick(getByLabelText("Threshold"));
    expect(useDspStore.getState().noiseGate.threshold).toBe(-40);
  });

  it("takes knob limits from the parameter table", () => {
    const { getByLabelText } = render(<NoiseGatePanel />);
    const release = getByLabelText("Release");
    expect(release.getAttribute("aria-valuemin")).toBe("1");
    expect(release.getAttribute("aria-valuemax")).toBe("1000");
  });
});
