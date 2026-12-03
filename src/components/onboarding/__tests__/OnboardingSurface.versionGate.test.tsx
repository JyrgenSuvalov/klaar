/**
 * Tests for the version-gate update flow through `OnboardingSurface`.
 *
 * Why this lives separately from `OnboardingSurface.persistence.test.tsx`:
 * that suite mocks `DriverUpdateRequiredDialog` to a stub that calls
 * `onUpdated` directly. Here we deliberately DO NOT mock that dialog — the
 * point is to verify that the real dialog's `invoke("install_driver")` call
 * routes back through `handleInstallSuccess`, which writes the file-backed
 * reboot-pending flag and transitions to `reboot-required`.
 *
 * Coverage:
 *   - update-required → click Update → install_driver resolves →
 *     `setRebootPending` called → screen becomes `reboot-required`
 *   - install_driver rejects with `CopyFailed` → screen becomes
 *     `install-failure` (the existing failure path is preserved for updates)
 *   - install_driver rejects with `UserCancelled` → screen stays on
 *     `update-required`, no `setRebootPending` write
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, act, waitFor } from "@testing-library/react";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@/state/onboardingPersistedStore", () => ({
  setRebootPending: vi.fn().mockResolvedValue(undefined),
  getRebootPending: vi.fn().mockResolvedValue(false),
  clearRebootPending: vi.fn().mockResolvedValue(undefined),
  getPendingPostInstallApps: vi.fn().mockResolvedValue(false),
  setPendingPostInstallApps: vi.fn().mockResolvedValue(undefined),
  clearPendingPostInstallApps: vi.fn().mockResolvedValue(undefined),
}));

// Mock the RebootRequiredDialog so we can assert the transition without
// engaging the real dialog's IPCs. Identical pattern to
// OnboardingSurface.persistence.test.tsx.
vi.mock("../RebootRequiredDialog", () => ({
  RebootRequiredDialog: () => <div data-testid="reboot-required-dialog" />,
}));

// Failure path renders InstallFailureDialog — stub it so we can detect the
// transition without depending on its internals.
vi.mock("../InstallFailureDialog", () => ({
  InstallFailureDialog: (props: {
    error: { kind: string; message?: string };
    onTryAgain: () => void;
  }) => (
    <div data-testid="install-failure-dialog">
      <div data-testid="error-kind">{props.error.kind}</div>
      <button onClick={props.onTryAgain}>Try Again</button>
    </div>
  ),
}));

// NOTE: `DriverUpdateRequiredDialog` is intentionally NOT mocked — the test
// drives the real dialog's button to exercise its `invoke("install_driver")`
// call path.

import { invoke } from "@tauri-apps/api/core";
import {
  setPendingPostInstallApps,
  setRebootPending,
} from "@/state/onboardingPersistedStore";
import { OnboardingSurface } from "../OnboardingSurface";

const invokeMock = invoke as unknown as ReturnType<typeof vi.fn>;
const setRebootPendingMock = setRebootPending as unknown as ReturnType<
  typeof vi.fn
>;

const setPendingPostInstallAppsMock = setPendingPostInstallApps as unknown as ReturnType<
  typeof vi.fn
>;

beforeEach(() => {
  invokeMock.mockReset();
  setRebootPendingMock.mockReset();
  setRebootPendingMock.mockResolvedValue(undefined);
  setPendingPostInstallAppsMock.mockClear();
  sessionStorage.clear();
});

describe("OnboardingSurface — version-gate update flow", () => {
  it("transitions to reboot-required and writes the flag when Update Driver succeeds", async () => {
    invokeMock.mockResolvedValue(undefined);

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-required" }}
        onDismiss={() => {}}
        installedVersion="0.9.0"
        minVersion="1.0.0"
      />,
    );

    // Sanity: we start on the update-required dialog (real one this time).
    expect(
      screen.getByRole("button", { name: "Update Driver" }),
    ).toBeDefined();

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });

    // The dialog's handleUpdate calls `invoke("install_driver")` …
    expect(invokeMock).toHaveBeenCalledWith("install_driver");

    // … and on success bubbles up to handleInstallSuccess, which writes the
    // file-backed flag and routes to the reboot-required screen.
    await waitFor(() => {
      expect(screen.getByTestId("reboot-required-dialog")).toBeDefined();
    });
    expect(setRebootPendingMock).toHaveBeenCalledTimes(1);
  });

  it("routes to install-failure when install_driver rejects with CopyFailed", async () => {
    invokeMock.mockRejectedValue({ kind: "CopyFailed", message: "disk full" });

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-required" }}
        onDismiss={() => {}}
        installedVersion="0.9.0"
        minVersion="1.0.0"
      />,
    );

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });

    await waitFor(() => {
      expect(screen.getByTestId("install-failure-dialog")).toBeDefined();
    });
    expect(screen.getByTestId("error-kind").textContent).toBe("CopyFailed");
    // Critically: failed updates must NOT write the reboot-pending flag —
    // the on-disk bundle was not replaced, so a reboot is meaningless.
    expect(setRebootPendingMock).not.toHaveBeenCalled();
  });

  it("stays on update-required and does not write the flag when the user cancels the macOS prompt", async () => {
    invokeMock.mockRejectedValue({ kind: "UserCancelled" });

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-required" }}
        onDismiss={() => {}}
        installedVersion="0.9.0"
        minVersion="1.0.0"
      />,
    );

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
      await Promise.resolve();
    });

    // Still on the update-required dialog — UserCancelled is silent in the
    // dialog (matches DriverInstallDialog behaviour).
    expect(
      screen.getByRole("button", { name: "Update Driver" }),
    ).toBeDefined();
    expect(screen.queryByTestId("reboot-required-dialog")).toBeNull();
    expect(screen.queryByTestId("install-failure-dialog")).toBeNull();
    expect(setRebootPendingMock).not.toHaveBeenCalled();
  });
});

describe("OnboardingSurface — optional driver update", () => {
  it("shows both versions and installs through the same reboot-required path", async () => {
    invokeMock.mockResolvedValue(undefined);

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-available" }}
        onDismiss={() => {}}
        installedVersion="1.0.0"
        minVersion="1.0.0"
        bundledVersion="1.0.1"
      />,
    );

    expect(screen.getByText("1.0.0")).toBeDefined();
    expect(screen.getByText("1.0.1")).toBeDefined();

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });

    expect(invokeMock).toHaveBeenCalledWith("install_driver");
    await waitFor(() => {
      expect(screen.getByTestId("reboot-required-dialog")).toBeDefined();
    });
    expect(setRebootPendingMock).toHaveBeenCalledTimes(1);
  });

  it("Not Now dismisses without installing", () => {
    const onDismiss = vi.fn();

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-available" }}
        onDismiss={onDismiss}
        installedVersion="1.0.0"
        minVersion="1.0.0"
        bundledVersion="1.0.1"
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Not Now" }));

    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(invokeMock).not.toHaveBeenCalled();
    expect(setRebootPendingMock).not.toHaveBeenCalled();
  });

  it("a failed optional update stays in the dialog with Not Now and Update Driver available", async () => {
    invokeMock.mockRejectedValueOnce({ kind: "CopyFailed", message: "disk full" });
    const onDismiss = vi.fn();

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-available" }}
        onDismiss={onDismiss}
        installedVersion="1.0.0"
        minVersion="1.0.0"
        bundledVersion="1.0.1"
      />,
    );

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });

    await waitFor(() => {
      expect(screen.getByRole("alert").textContent).toContain("disk full");
    });
    // No blocking failure screen, nothing persisted to resurrect it.
    expect(screen.queryByTestId("install-failure-dialog")).toBeNull();
    expect(sessionStorage.getItem("klaar.onboarding.activeScreen")).toBeNull();
    expect(setRebootPendingMock).not.toHaveBeenCalled();

    // Both ways forward are still there: retry succeeds as an update …
    invokeMock.mockResolvedValueOnce(undefined);
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });
    await waitFor(() => {
      expect(screen.getByTestId("reboot-required-dialog")).toBeDefined();
    });
    expect(setRebootPendingMock).toHaveBeenCalledTimes(1);
    // … and never through the first-install success path.
    await Promise.resolve();
    expect(setPendingPostInstallAppsMock).not.toHaveBeenCalled();
  });

  it("Not Now is still reachable after a failed optional update", async () => {
    invokeMock.mockRejectedValue({ kind: "CopyFailed", message: "disk full" });
    const onDismiss = vi.fn();

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-available" }}
        onDismiss={onDismiss}
        installedVersion="1.0.0"
        minVersion="1.0.0"
        bundledVersion="1.0.1"
      />,
    );

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });
    await waitFor(() => expect(screen.getByRole("alert")).toBeDefined());

    fireEvent.click(screen.getByRole("button", { name: "Not Now" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(setPendingPostInstallAppsMock).not.toHaveBeenCalled();
  });

  it("the required update has no way to skip it", () => {
    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-required" }}
        onDismiss={() => {}}
        installedVersion="0.9.0"
        minVersion="1.0.0"
      />,
    );

    expect(screen.queryByRole("button", { name: "Not Now" })).toBeNull();
  });
});

describe("OnboardingSurface — failed required update", () => {
  it("Try Again returns to the update screen, and success skips first-install setup", async () => {
    invokeMock.mockRejectedValueOnce({ kind: "CopyFailed", message: "disk full" });

    render(
      <OnboardingSurface
        initialScreen={{ kind: "update-required" }}
        onDismiss={() => {}}
        installedVersion="0.9.0"
        minVersion="1.0.0"
      />,
    );

    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });
    await waitFor(() => {
      expect(screen.getByTestId("install-failure-dialog")).toBeDefined();
    });

    fireEvent.click(screen.getByRole("button", { name: "Try Again" }));
    // Back on the update dialog, not the first-install dialog.
    expect(screen.getByRole("button", { name: "Update Driver" })).toBeDefined();

    invokeMock.mockResolvedValueOnce(undefined);
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    });
    await waitFor(() => {
      expect(screen.getByTestId("reboot-required-dialog")).toBeDefined();
    });
    expect(setRebootPendingMock).toHaveBeenCalledTimes(1);
    await Promise.resolve();
    expect(setPendingPostInstallAppsMock).not.toHaveBeenCalled();
  });
});
