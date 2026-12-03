import { vi } from "vitest";
import { act, render } from "@testing-library/react";
import type { RestoreSessionResult } from "@/generated/ipc/RestoreSessionResult";

// ── Mocks ──────────────────────────────────────────────────────────────────
//
// App pulls in stores, IPC, and many child components. We stub the children
// (which themselves invoke Tauri IPC at mount) and drive the state via the
// real Zustand stores — that lets us assert the rendered banner DOM directly
// without spinning up the full panel tree.

vi.mock("@tauri-apps/api/core", () => ({
  // Stub invoke per command — different App-mount IPC calls expect different shapes.
  invoke: vi.fn((cmd: string) => {
    switch (cmd) {
      case "list_input_devices":
      case "list_output_devices":
        return Promise.resolve([]);
      case "list_profiles":
        return Promise.resolve([]);
      case "restore_session": {
        const result: RestoreSessionResult = {
          settings: {
            inputDeviceId: null,
            activeProfileId: null,
            autoLaunch: false,
            processingEnabled: true,
            launchAgentArgsVersion: 0,
          },
          loadedProfileParams: null,
          warnings: [],
          engineStarted: false,
          engineStartError: null,
          inputDeviceMissing: false,
        };
        return Promise.resolve(result);
      }
      default:
        return Promise.resolve(undefined);
    }
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("@/components/DeviceSelector", () => ({
  DeviceSelector: () => <div data-testid="device-selector" />,
}));
vi.mock("@/components/ProcessingToggle", () => ({
  ProcessingToggle: () => <div />,
}));
vi.mock("@/components/ProfileSelector", () => ({
  ProfileSelector: () => <div />,
}));
vi.mock("@/components/ProfileActions", () => ({
  ProfileActions: () => <div />,
}));
vi.mock("@/components/SettingsPanel", () => ({
  SettingsPanel: () => <div />,
}));
// Render probes: how often App's children render, and what the meters draw.
const probe = vi.hoisted(() => ({
  panelRenders: 0,
  meterLevels: [] as number[],
}));

vi.mock("@/components/controls/Meter", () => ({
  Meter: ({ level }: { level: number }) => {
    probe.meterLevels.push(level);
    return <div data-testid="meter" />;
  },
}));
vi.mock("@/components/panels/NoiseGatePanel", () => ({
  NoiseGatePanel: () => {
    probe.panelRenders++;
    return <div />;
  },
}));
vi.mock("@/components/panels/DeEsserPanel", () => ({
  DeEsserPanel: () => <div />,
}));
vi.mock("@/components/panels/CompressorPanel", () => ({
  CompressorPanel: () => <div />,
}));
vi.mock("@/components/panels/LimiterPanel", () => ({
  LimiterPanel: () => <div />,
}));
vi.mock("@/components/eq/EqPanel", () => ({
  EqPanel: () => <div />,
}));
vi.mock("@/components/panels/RecordPlaybackPanel", () => ({
  RecordPlaybackPanel: () => <div />,
}));
vi.mock("@/hooks/useMicPermissionRecheck", () => ({
  useMicPermissionRecheck: () => {},
}));

import App from "./App";
import { useEngineStore } from "@/store/engineStore";
import { useProfileStore } from "@/store/profileStore";

describe("App error banners", () => {
  beforeEach(() => {
    useEngineStore.setState({ engineError: null });
    useProfileStore.setState({ profileError: null });
  });

  it("engine error banner has role=alert", () => {
    useEngineStore.setState({
      engineError: { type: "generic", message: "boom" },
    });
    const { getAllByRole } = render(<App />);
    const alerts = getAllByRole("alert");
    expect(alerts.some((el) => el.textContent?.includes("boom"))).toBe(true);
  });

  it("profile error banner has role=alert", () => {
    useProfileStore.setState({ profileError: "Failed to save profile" });
    const { getAllByRole } = render(<App />);
    const alerts = getAllByRole("alert");
    expect(
      alerts.some((el) => el.textContent?.includes("Failed to save profile")),
    ).toBe(true);
  });
});

describe("App meter updates", () => {
  it("re-render only the meters, not App or its panels", () => {
    render(<App />);
    probe.panelRenders = 0;
    probe.meterLevels = [];

    act(() => {
      const { smoothedMeters, peakMeters } = useEngineStore.getState();
      useEngineStore.setState({
        smoothedMeters: { ...smoothedMeters, inputLevel: -12.5 },
        peakMeters: { ...peakMeters, inputLevel: -10 },
      });
    });

    // The input meter redrew with the new level...
    expect(probe.meterLevels).toContain(-12.5);
    // ...and App did not re-render (it would re-render every child panel).
    expect(probe.panelRenders).toBe(0);
  });
});
