/**
 * Tests for `EnumerationGate` — optional update to the driver shipped in the
 * app.
 *
 * `MIN_DRIVER_VERSION` only moves on ABI changes, so a driver bug fix reaches
 * existing installs through this offer: installed >= MIN but < bundled →
 * `update-available`, which the user may defer for the session.
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));
vi.mock("@tauri-apps/api/app", () => ({
  getVersion: vi.fn().mockResolvedValue("1.0.0"),
}));

vi.mock("@/store/onboardingPersistedStore", () => ({
  getRebootPending: vi.fn().mockResolvedValue(false),
  setRebootPending: vi.fn().mockResolvedValue(undefined),
  clearRebootPending: vi.fn().mockResolvedValue(undefined),
  getPendingPostInstallApps: vi.fn().mockResolvedValue(false),
  setPendingPostInstallApps: vi.fn().mockResolvedValue(undefined),
  clearPendingPostInstallApps: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../OnboardingSurface", () => ({
  OnboardingSurface: (props: {
    initialScreen: { kind: string };
    onDismiss: () => void;
    installedVersion?: string | null;
    bundledVersion?: string | null;
  }) => (
    <div data-testid="onboarding-surface">
      <div data-testid="surface-screen-kind">{props.initialScreen.kind}</div>
      <div data-testid="surface-versions">
        {props.installedVersion}→{props.bundledVersion}
      </div>
      <button onClick={props.onDismiss}>dismiss</button>
    </div>
  ),
}));

vi.mock("../OnboardingErrorBoundary", () => ({
  OnboardingErrorBoundary: ({ children }: { children: React.ReactNode }) => (
    <>{children}</>
  ),
}));

vi.mock("@/components/updates/UpdateAvailableBanner", () => ({
  UpdateAvailableBanner: () => null,
}));

vi.mock("@/lib/reportFrontendError", () => ({
  reportFrontendError: vi.fn().mockResolvedValue(undefined),
}));

import { EnumerationGate } from "../EnumerationGate";
import { deferDriverUpdate } from "../persistence";
import { invoke } from "@tauri-apps/api/core";

const invokeMock = vi.mocked(invoke);

function mockVersions(installed: string, min: string, bundled: string | null | Error) {
  invokeMock.mockImplementation((cmd: string) => {
    if (cmd === "is_driver_installed") return Promise.resolve(true);
    if (cmd === "is_driver_file_present") return Promise.resolve(true);
    if (cmd === "get_installed_driver_version") return Promise.resolve(installed);
    if (cmd === "get_min_driver_version") return Promise.resolve(min);
    if (cmd === "get_bundled_driver_version") {
      return bundled instanceof Error ? Promise.reject(bundled) : Promise.resolve(bundled);
    }
    return Promise.resolve(null);
  });
}

function renderGate() {
  render(
    <EnumerationGate>
      <div>main-ui</div>
    </EnumerationGate>,
  );
}

beforeEach(() => {
  sessionStorage.clear();
  invokeMock.mockReset();
});

describe("EnumerationGate — optional driver update", () => {
  it("offers the update when the bundled driver is newer than the installed one", async () => {
    mockVersions("1.0.0", "1.0.0", "1.0.1");
    renderGate();

    await waitFor(() => {
      expect(screen.getByTestId("surface-screen-kind").textContent).toBe("update-available");
    });
    expect(screen.getByTestId("surface-versions").textContent).toBe("1.0.0→1.0.1");
    expect(screen.queryByText("main-ui")).toBeNull();
  });

  it("goes to main UI when installed and bundled match", async () => {
    mockVersions("1.0.1", "1.0.0", "1.0.1");
    renderGate();

    await waitFor(() => expect(screen.getByText("main-ui")).toBeDefined());
    expect(screen.queryByTestId("onboarding-surface")).toBeNull();
  });

  it("goes to main UI when the installed driver is newer than the bundled one", async () => {
    mockVersions("1.0.2", "1.0.0", "1.0.1");
    renderGate();

    await waitFor(() => expect(screen.getByText("main-ui")).toBeDefined());
  });

  it("the MIN_DRIVER_VERSION requirement wins over the optional offer", async () => {
    mockVersions("0.9.0", "1.0.0", "1.0.1");
    renderGate();

    await waitFor(() => {
      expect(screen.getByTestId("surface-screen-kind").textContent).toBe("update-required");
    });
  });

  it("falls through to main UI when the bundled version can't be read", async () => {
    mockVersions("1.0.0", "1.0.0", new Error("resource resolve failed"));
    renderGate();

    await waitFor(() => expect(screen.getByText("main-ui")).toBeDefined());
  });

  it("falls through to main UI when no driver is bundled", async () => {
    mockVersions("1.0.0", "1.0.0", null);
    renderGate();

    await waitFor(() => expect(screen.getByText("main-ui")).toBeDefined());
  });

  it("dismissing defers the offer: a later re-evaluation does not show it again", async () => {
    mockVersions("1.0.0", "1.0.0", "1.0.1");
    renderGate();

    await waitFor(() => {
      expect(screen.getByTestId("surface-screen-kind").textContent).toBe("update-available");
    });
    fireEvent.click(screen.getByText("dismiss"));
    await waitFor(() => expect(screen.getByText("main-ui")).toBeDefined());

    // Window focus re-runs the full gate.
    const callsBefore = invokeMock.mock.calls.length;
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    await waitFor(() => expect(invokeMock.mock.calls.length).toBeGreaterThan(callsBefore));
    await waitFor(() => expect(screen.getByText("main-ui")).toBeDefined());
    expect(screen.queryByTestId("onboarding-surface")).toBeNull();
  });

  it("a deferral only covers the version that was deferred", async () => {
    deferDriverUpdate("1.0.1");
    mockVersions("1.0.0", "1.0.0", "1.0.2");
    renderGate();

    await waitFor(() => {
      expect(screen.getByTestId("surface-screen-kind").textContent).toBe("update-available");
    });
  });
});
