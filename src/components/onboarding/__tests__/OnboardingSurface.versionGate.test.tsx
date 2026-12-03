/**
 * Driver update flows through `OnboardingSurface` with the real dialogs and
 * onboarding store, against `fakeBackend`. What matters is the screen the
 * user ends up on and what was written to `onboarding-state.json`: a
 * successful update must leave a pending reboot and never the first-install
 * conferencing-apps flag; a failed or cancelled one must leave nothing.
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import { OnboardingSurface } from "../OnboardingSurface";
import { STORAGE_KEY_ACTIVE_SCREEN } from "../persistence";
import { installFakeBackend, settle, type FakeBackend } from "./fakeBackend";

const REBOOT = "Klaar driver installed";
const FAILURE = "Something went wrong installing the driver";
const PENDING_REBOOT = { rebootPending: { value: true, bootTimestamp: 1_000 } };
const COPY_FAILED = { kind: "CopyFailed", message: "disk full" };

let fake: FakeBackend;

beforeEach(() => {
  sessionStorage.clear();
  fake = installFakeBackend({ installedVersion: "0.9.0", bundledVersion: "1.0.1" });
});

function renderRequired() {
  render(
    <OnboardingSurface
      initialScreen={{ kind: "update-required" }}
      onDismiss={() => {}}
      installedVersion="0.9.0"
      minVersion="1.0.0"
    />,
  );
}

function renderOptional(onDismiss = vi.fn()) {
  render(
    <OnboardingSurface
      initialScreen={{ kind: "update-available" }}
      onDismiss={onDismiss}
      installedVersion="1.0.0"
      minVersion="1.0.0"
      bundledVersion="1.0.1"
    />,
  );
  return onDismiss;
}

async function clickUpdate() {
  fireEvent.click(screen.getByRole("button", { name: "Update Driver" }));
  await settle();
}

describe("required driver update", () => {
  it("success leads to the reboot prompt with a pending reboot on disk", async () => {
    renderRequired();
    await clickUpdate();

    expect(screen.getByRole("heading", { name: REBOOT })).toBeDefined();
    expect(fake.onboardingFile).toEqual(PENDING_REBOOT);
    expect(fake.engineRebootPending).toBe(true);
  });

  it("a copy failure shows the failure screen and records no reboot", async () => {
    fake.installErrors.push(COPY_FAILED);
    renderRequired();
    await clickUpdate();

    expect(screen.getByRole("heading", { name: FAILURE })).toBeDefined();
    expect(fake.onboardingFile).toBeNull();
  });

  it("cancelling the macOS prompt stays on the update screen", async () => {
    fake.installErrors.push({ kind: "UserCancelled" });
    renderRequired();
    await clickUpdate();

    expect(screen.getByRole("button", { name: "Update Driver" })).toBeDefined();
    expect(screen.queryByRole("heading", { name: FAILURE })).toBeNull();
    expect(fake.onboardingFile).toBeNull();
  });

  it("has no way to skip it", () => {
    renderRequired();
    expect(screen.queryByRole("button", { name: "Not Now" })).toBeNull();
  });

  it("Try Again returns to the update screen, and success skips first-install setup", async () => {
    fake.installErrors.push(COPY_FAILED);
    renderRequired();
    await clickUpdate();
    expect(screen.getByRole("heading", { name: FAILURE })).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Try Again" }));
    await clickUpdate();

    expect(screen.getByRole("heading", { name: REBOOT })).toBeDefined();
    expect(fake.onboardingFile).toEqual(PENDING_REBOOT);
  });
});

describe("optional driver update", () => {
  it("shows both versions; success leads to the reboot prompt", async () => {
    renderOptional();
    expect(screen.getByText("1.0.0")).toBeDefined();
    expect(screen.getByText("1.0.1")).toBeDefined();

    await clickUpdate();

    expect(screen.getByRole("heading", { name: REBOOT })).toBeDefined();
    expect(fake.onboardingFile).toEqual(PENDING_REBOOT);
  });

  it("Not Now dismisses without installing", async () => {
    const onDismiss = renderOptional();
    fireEvent.click(screen.getByRole("button", { name: "Not Now" }));
    await settle();

    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(fake.installs).toBe(0);
    expect(fake.onboardingFile).toBeNull();
  });

  it("a failure stays in the dialog; retry and Not Now both still work", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    fake.installErrors.push(COPY_FAILED);
    const onDismiss = renderOptional();
    await clickUpdate();

    expect(screen.getByRole("alert").textContent).toContain("disk full");
    expect(screen.queryByRole("heading", { name: FAILURE })).toBeNull();
    expect(sessionStorage.getItem(STORAGE_KEY_ACTIVE_SCREEN)).toBeNull();
    expect(fake.onboardingFile).toBeNull();
    expect(screen.getByRole("button", { name: "Not Now" })).toBeDefined();

    await clickUpdate();
    expect(screen.getByRole("heading", { name: REBOOT })).toBeDefined();
    expect(fake.onboardingFile).toEqual(PENDING_REBOOT);
    expect(onDismiss).not.toHaveBeenCalled();
  });

  it("Not Now is still reachable after a failure", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    fake.installErrors.push(COPY_FAILED);
    const onDismiss = renderOptional();
    await clickUpdate();

    fireEvent.click(screen.getByRole("button", { name: "Not Now" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});
