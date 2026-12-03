/**
 * `EnumerationGate` end to end: the gate, the onboarding dialogs and the
 * file-backed onboarding store run for real against `fakeBackend`, and the
 * tests assert on the screen the user ends up on and on what the backend
 * was left holding (the onboarding-state file, the engine's reboot flag).
 */

import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import { EnumerationGate } from "../EnumerationGate";
import { STORAGE_KEY_ACTIVE_SCREEN, STORAGE_KEY_MOUNT_COUNT } from "../persistence";
import { installFakeBackend, settle, type FakeBackend } from "./fakeBackend";

const SCREEN = {
  install: "Install the Klaar audio driver",
  loadPending: "Restart your Mac to finish setting up Klaar",
  update: "Update the Klaar audio driver",
  apps: "One last step — tell your apps to listen to Klaar",
  failure: "Something went wrong installing the driver",
  reboot: "Klaar driver installed",
} as const;

const MAIN = "main-ui";

function renderGate() {
  return render(
    <EnumerationGate>
      <div>{MAIN}</div>
    </EnumerationGate>,
  );
}

/** Wait for the gate to land on `heading`, or on the main UI. */
async function expectScreen(heading: string) {
  if (heading === MAIN) {
    expect(await screen.findByText(MAIN)).toBeDefined();
    expect(screen.queryByRole("heading")).toBeNull();
  } else {
    expect(await screen.findByRole("heading", { name: heading })).toBeDefined();
    expect(screen.queryByText(MAIN)).toBeNull();
  }
}

async function focusWindow() {
  act(() => {
    window.dispatchEvent(new Event("focus"));
  });
  await settle();
}

function persistFailure(message = "disk full") {
  sessionStorage.setItem(
    STORAGE_KEY_ACTIVE_SCREEN,
    JSON.stringify({ kind: "install-failure", error: { kind: "CopyFailed", message } }),
  );
}

let fake: FakeBackend;

beforeEach(() => {
  sessionStorage.clear();
  fake = installFakeBackend();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("driver enumeration", () => {
  it("installed and current → main UI", async () => {
    renderGate();
    await expectScreen(MAIN);
  });

  it("no driver on disk → install screen", async () => {
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    renderGate();
    await expectScreen(SCREEN.install);
  });

  it("driver on disk but not loaded → restart prompt; Retry lets the user in once it loads", async () => {
    fake.driverInstalled = false;
    renderGate();
    await expectScreen(SCREEN.loadPending);

    fake.driverInstalled = true;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await expectScreen(MAIN);
  });

  it("Restart Now asks macOS to restart; cancelling or failing keeps the dialog", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    fake.driverInstalled = false;
    fake.rebootErrors.push({ kind: "UserCancelled" }, { kind: "OsascriptFailed", message: "-1743" });
    renderGate();
    await expectScreen(SCREEN.loadPending);
    const restart = () => screen.getByRole("button", { name: /^Restart/ });

    fireEvent.click(restart());
    await settle();
    expect(fake.reboots).toBe(1);
    expect(screen.queryByText(/Apple menu/)).toBeNull();
    expect(restart().textContent).toBe("Restart Now");

    fireEvent.click(restart());
    await settle();
    expect(fake.reboots).toBe(2);
    expect(screen.getByText("Please restart your Mac via the Apple menu.")).toBeDefined();
    await expectScreen(SCREEN.loadPending);
  });

  it("re-checks when the device list changes", async () => {
    renderGate();
    await expectScreen(MAIN);

    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    await fake.emit("audio://devices-changed");
    await expectScreen(SCREEN.install);
  });

  it("fails open to the main UI when the check itself errors", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    fake.failing.add("is_driver_installed");
    renderGate();
    await expectScreen(MAIN);
  });
});

describe("reboot pending (decided by the backend)", () => {
  it("shows the reboot prompt, even while the driver isn't enumerable yet", async () => {
    fake.rebootPending = true;
    fake.driverInstalled = false;
    renderGate();
    await expectScreen(SCREEN.reboot);
    await settle();
    await expectScreen(SCREEN.reboot);
  });

  it("wins over a failure persisted earlier in the session, and clears it", async () => {
    fake.rebootPending = true;
    persistFailure();
    renderGate();

    // First paint is the rehydrated failure; the gate's check then finds the
    // pending reboot, and the mounted surface follows it.
    expect(screen.getByRole("heading", { name: SCREEN.failure })).toBeDefined();
    await settle();
    await expectScreen(SCREEN.reboot);
    expect(sessionStorage.getItem(STORAGE_KEY_ACTIVE_SCREEN)).toBeNull();

    cleanup();
    renderGate();
    await expectScreen(SCREEN.reboot);
  });

  it("replaces a restored failure when a focus re-check finds a pending reboot", async () => {
    persistFailure();
    renderGate();
    await settle();
    await expectScreen(SCREEN.failure);

    fake.rebootPending = true;
    await focusWindow();
    await expectScreen(SCREEN.reboot);
  });

  it("follows the backend's answer, not the record in the file", async () => {
    // The file still holds a record, but the backend says the reboot is done
    // (the rule itself is tested in Rust).
    fake.onboardingFile = { rebootPending: { value: true, bootTimestamp: 1_000 } };
    renderGate();
    await expectScreen(MAIN);
    expect(fake.calls).toContain("get_reboot_pending");
  });

  it("is re-checked on window focus", async () => {
    renderGate();
    await expectScreen(MAIN);

    fake.rebootPending = true;
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    await focusWindow();
    await expectScreen(SCREEN.reboot);
  });

  it("Later re-affirms the pending reboot", async () => {
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    renderGate();
    await expectScreen(SCREEN.install);
    fireEvent.click(screen.getByRole("button", { name: "Install Driver" }));
    await expectScreen(SCREEN.reboot);

    fireEvent.click(screen.getByRole("button", { name: "Later" }));
    await expectScreen(MAIN);
    expect(fake.calls.filter((c) => c === "mark_reboot_pending")).toHaveLength(2);
    expect(fake.rebootPending).toBe(true);
  });

  it("keeps the reboot prompt when the pending reboot couldn't be written to disk", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    fake.markWriteFails = true;
    renderGate();
    await expectScreen(SCREEN.install);
    fireEvent.click(screen.getByRole("button", { name: "Install Driver" }));
    await expectScreen(SCREEN.reboot);

    // The bundle is on disk but not loaded: without the backend still
    // answering "pending", the gate would move the user to load-pending.
    fake.driverFilePresent = true;
    await focusWindow();
    await expectScreen(SCREEN.reboot);
  });
});

describe("first install → reboot → conferencing apps", () => {
  it("routes through the conferencing-apps screen exactly once after the reboot", async () => {
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    renderGate();
    await expectScreen(SCREEN.install);

    fireEvent.click(screen.getByRole("button", { name: "Install Driver" }));
    await expectScreen(SCREEN.reboot);
    await settle();
    expect(fake.onboardingFile).toEqual({ pendingPostInstallApps: { value: true } });
    expect(fake.rebootPending).toBe(true);

    // Reboot: the backend sees a new boot, the driver loads, the app relaunches.
    cleanup();
    sessionStorage.clear();
    fake.rebootPending = false;
    fake.driverInstalled = true;
    renderGate();
    await expectScreen(SCREEN.apps);

    fireEvent.click(screen.getByRole("button", { name: "Done" }));
    await expectScreen(MAIN);
    await settle();
    expect(fake.onboardingFile).toEqual({});

    // Next launch goes straight to the main UI.
    cleanup();
    renderGate();
    await expectScreen(MAIN);
  });

  it("a required driver update reboots without the conferencing-apps screen", async () => {
    fake.installedVersion = "0.9.0";
    renderGate();
    await expectScreen(SCREEN.update);

    fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    await expectScreen(SCREEN.reboot);
    await settle();
    expect(fake.rebootPending).toBe(true);
    expect(fake.onboardingFile).toBeNull();
  });

  it("the reboot prompt comes before the conferencing-apps screen", async () => {
    fake.rebootPending = true;
    fake.onboardingFile = { pendingPostInstallApps: { value: true } };
    renderGate();
    await expectScreen(SCREEN.reboot);
    expect(fake.onboardingFile).toMatchObject({ pendingPostInstallApps: { value: true } });
  });

  it("a corrupt state file lets the user in and is reset", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    fake.onboardingFile = "corrupt";
    renderGate();
    await expectScreen(MAIN);
    expect(fake.onboardingFile).toEqual({});
  });
});

describe("re-evaluation during an install", () => {
  it("keeps the install flow when focus returns mid-install and lands on the reboot prompt", async () => {
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    renderGate();
    await expectScreen(SCREEN.install);

    const finishInstall = fake.holdNextInstall();
    fireEvent.click(screen.getByRole("button", { name: "Install Driver" }));
    await settle();
    expect(screen.getByRole("button", { name: "Installing…" })).toBeDefined();

    // Back from the password prompt: the bundle is on disk but not loaded,
    // which on its own the gate would show as load-pending.
    fake.driverFilePresent = true;
    await focusWindow();
    await expectScreen(SCREEN.install);
    expect(screen.getByRole("button", { name: "Installing…" })).toBeDefined();

    await finishInstall();
    await expectScreen(SCREEN.reboot);
    await settle();
    expect(fake.rebootPending).toBe(true);
    expect(fake.onboardingFile).toEqual({ pendingPostInstallApps: { value: true } });

    // Later re-checks agree with what the user sees.
    await focusWindow();
    await expectScreen(SCREEN.reboot);
  });

  it("keeps the update flow when focus returns mid-update", async () => {
    fake.installedVersion = "0.9.0";
    renderGate();
    await expectScreen(SCREEN.update);

    const finishInstall = fake.holdNextInstall();
    fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
    await settle();
    fake.driverInstalled = false;
    await focusWindow();
    await expectScreen(SCREEN.update);
    expect(screen.getByRole("button", { name: "Updating…" })).toBeDefined();

    await finishInstall();
    await expectScreen(SCREEN.reboot);
  });

  it("follows the gate again once the install has failed", async () => {
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    fake.installErrors.push({ kind: "CopyFailed", message: "disk full" });
    renderGate();
    await expectScreen(SCREEN.install);

    const finishInstall = fake.holdNextInstall();
    fireEvent.click(screen.getByRole("button", { name: "Install Driver" }));
    await settle();
    await focusWindow();
    await finishInstall();
    await expectScreen(SCREEN.failure);

    // Same decision as before the install: the failure stays up.
    await focusWindow();
    await expectScreen(SCREEN.failure);

    // A different decision replaces it.
    fake.driverFilePresent = true;
    await focusWindow();
    await expectScreen(SCREEN.loadPending);
  });
});

describe("optional driver update", () => {
  it("offers the update when the bundled driver is newer", async () => {
    fake.bundledVersion = "1.0.1";
    renderGate();
    await expectScreen(SCREEN.update);
    expect(screen.getByText("1.0.0")).toBeDefined();
    expect(screen.getByText("1.0.1")).toBeDefined();
    expect(screen.getByRole("button", { name: "Not Now" })).toBeDefined();
  });

  it.each([
    ["installed and bundled match", "1.0.1", "1.0.1"],
    ["installed is newer than bundled", "1.0.2", "1.0.1"],
    ["no driver is bundled", "1.0.0", null],
  ])("goes to the main UI when %s", async (_case, installed, bundled) => {
    fake.installedVersion = installed;
    fake.bundledVersion = bundled;
    renderGate();
    await expectScreen(MAIN);
  });

  it("goes to the main UI when the bundled version can't be read", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    fake.failing.add("get_bundled_driver_version");
    renderGate();
    await expectScreen(MAIN);
  });

  it("the MIN_DRIVER_VERSION requirement wins and can't be skipped", async () => {
    fake.installedVersion = "0.9.0";
    fake.bundledVersion = "1.0.1";
    renderGate();
    await expectScreen(SCREEN.update);
    expect(screen.queryByRole("button", { name: "Not Now" })).toBeNull();
  });

  it("Not Now defers that version for the session; a newer bundle is offered again", async () => {
    fake.bundledVersion = "1.0.1";
    renderGate();
    await expectScreen(SCREEN.update);

    fireEvent.click(screen.getByRole("button", { name: "Not Now" }));
    await expectScreen(MAIN);
    await focusWindow();
    await expectScreen(MAIN);

    fake.bundledVersion = "1.0.2";
    await focusWindow();
    await expectScreen(SCREEN.update);
  });
});

describe("session rehydration and remount heartbeat", () => {
  it("restores a persisted install failure on first paint and keeps it", async () => {
    persistFailure("disk full");
    renderGate();

    expect(screen.getByRole("heading", { name: SCREEN.failure })).toBeDefined();
    await settle();
    await expectScreen(SCREEN.failure);

    // The gate still decides the install is needed: that's what the failure
    // stands for, so a re-check keeps it up.
    fake.driverInstalled = false;
    fake.driverFilePresent = false;
    await focusWindow();
    await expectScreen(SCREEN.failure);
    fireEvent.click(screen.getByRole("button", { name: "Show details" }));
    expect(screen.getByText("disk full")).toBeDefined();
  });

  it("keeps a restored failed update while the update is still required", async () => {
    sessionStorage.setItem(
      STORAGE_KEY_ACTIVE_SCREEN,
      JSON.stringify({
        kind: "install-failure",
        error: { kind: "CopyFailed", message: "disk full" },
        retry: "update-required",
      }),
    );
    fake.installedVersion = "0.9.0";
    renderGate();
    await focusWindow();
    await expectScreen(SCREEN.failure);

    fireEvent.click(screen.getByRole("button", { name: "Try Again" }));
    await expectScreen(SCREEN.update);
  });

  it.each([
    [
      "update-required",
      SCREEN.update,
      () => {
        fake.installedVersion = "0.9.0";
      },
    ],
    [
      "load-pending",
      SCREEN.loadPending,
      () => {
        fake.driverInstalled = false;
      },
    ],
  ])(
    "a reload after following the gate to %s doesn't bring back the restored failure",
    async (_decision, heading, arrange) => {
      persistFailure();
      renderGate();
      await settle();
      await expectScreen(SCREEN.failure);

      arrange();
      await focusWindow();
      await expectScreen(heading);

      // Webview reload: the gate rehydrates whatever sessionStorage holds.
      cleanup();
      renderGate();
      await settle();
      await expectScreen(heading);
    },
  );

  it("restores a persisted required update on first paint", () => {
    sessionStorage.setItem(STORAGE_KEY_ACTIVE_SCREEN, JSON.stringify({ kind: "update-required" }));
    renderGate();
    expect(screen.getByRole("heading", { name: SCREEN.update })).toBeDefined();
  });

  it("discards a malformed persisted screen and evaluates normally", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    sessionStorage.setItem(STORAGE_KEY_ACTIVE_SCREEN, JSON.stringify({ kind: "garbage" }));
    renderGate();
    expect(sessionStorage.getItem(STORAGE_KEY_ACTIVE_SCREEN)).toBeNull();
    await expectScreen(MAIN);
  });

  it("reports a webview remount that lands on a persisted screen", async () => {
    sessionStorage.setItem(STORAGE_KEY_MOUNT_COUNT, "1");
    persistFailure("boom");
    renderGate();
    await settle();

    expect(fake.reports).toHaveLength(1);
    expect(fake.reports[0]).toMatchObject({
      component: "EnumerationGate",
      context: { mountCount: 2, persistedScreenKind: "install-failure" },
    });
    expect(fake.reports[0].message).toContain("webview remounted");
  });

  it.each([
    ["the first mount of a session with a persisted screen", null, true, false],
    ["a remount without a persisted screen", "1", false, false],
    ["a remount into a pending reboot", "1", false, true],
  ])("does not report %s", async (_case, mountCount, persisted, rebootPending) => {
    if (mountCount) sessionStorage.setItem(STORAGE_KEY_MOUNT_COUNT, mountCount);
    if (persisted) persistFailure();
    if (rebootPending) {
      fake.rebootPending = true;
    }
    renderGate();
    await settle();
    expect(fake.reports).toEqual([]);
  });
});
