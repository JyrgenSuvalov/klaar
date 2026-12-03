import { vi, describe, it, expect, beforeEach } from "vitest";
import { render, fireEvent, screen } from "@testing-library/react";

const invokeMock = vi.fn((..._args: unknown[]) => Promise.resolve(undefined as unknown));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: unknown) => invokeMock(cmd, args),
}));

import { LimiterPanel } from "./LimiterPanel";
import { useDspStore, DEFAULT_DSP_STATE } from "@/store/dspStore";

beforeEach(() => {
  invokeMock.mockClear();
  useDspStore.setState(structuredClone(DEFAULT_DSP_STATE));
});

describe("EffectPanel (via LimiterPanel)", () => {
  it("bypass switch bypasses the effect, dims the panel and disables its knobs", () => {
    render(<LimiterPanel />);
    const region = screen.getByRole("region", { name: "Limiter" });
    const ceiling = screen.getByLabelText("Ceiling");
    expect(region.className).not.toContain("bypassed");
    expect(ceiling.getAttribute("aria-disabled")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Limiter enabled" }));

    expect(invokeMock).toHaveBeenCalledWith("set_bypass", { effect: "limiter", bypassed: true });
    expect(region.className).toContain("bypassed");
    expect(ceiling.getAttribute("aria-disabled")).toBe("true");
  });

  it("knobs edit their own parameter and show the store value", () => {
    useDspStore.setState({ limiter: { ...DEFAULT_DSP_STATE.limiter, release: 250 } });
    render(<LimiterPanel />);
    const release = screen.getByLabelText("Release");
    expect(release.getAttribute("aria-valuenow")).toBe("250");

    fireEvent.keyDown(release, { key: "ArrowUp" });

    expect(invokeMock).toHaveBeenCalledWith(
      "set_param",
      expect.objectContaining({ effect: "limiter", param: "release" }),
    );
    expect(useDspStore.getState().limiter.ceiling).toBe(DEFAULT_DSP_STATE.limiter.ceiling);
  });
});
