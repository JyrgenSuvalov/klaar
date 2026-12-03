/**
 * Tests for `onboardingPersistedStore`.
 *
 * Reboot-pending is decided by the backend (`get_reboot_pending` /
 * `mark_reboot_pending`, unit-tested in `commands/system.rs`); here we only
 * check that the store asks it rather than reading the file, and that the
 * frontend-owned `pendingPostInstallApps` key round-trips without disturbing
 * the backend's `rebootPending` record.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";
import type { OnboardingPersistedState } from "@/generated/ipc/OnboardingPersistedState";
import {
  clearPendingPostInstallApps,
  getPendingPostInstallApps,
  getRebootPending,
  setPendingPostInstallApps,
  setRebootPending,
} from "./onboardingPersistedStore";

const invokeMock = vi.mocked(invoke);

const RECORD = { value: true, bootTimestamp: 1_700_000_000 } as const;

/**
 * In-memory `onboarding-state.json` behind the read/write IPCs. The
 * reboot-pending commands answer from `rebootPending` without looking at
 * the file, so a test can tell whether the store asked the backend.
 */
function mockBackend(opts: {
  initialFile?: OnboardingPersistedState | null;
  rebootPending?: boolean;
  corruptOnRead?: boolean;
  failing?: string[];
}) {
  let file: OnboardingPersistedState | null = opts.initialFile ?? null;
  let corrupt = opts.corruptOnRead ?? false;
  let marks = 0;

  invokeMock.mockImplementation((cmd: string, args?: unknown) => {
    if (opts.failing?.includes(cmd)) return Promise.reject(new Error(`${cmd} failed`));
    switch (cmd) {
      case "read_onboarding_state":
        if (corrupt) {
          return Promise.reject(new Error("parse onboarding state: expected `,` or `}`"));
        }
        return Promise.resolve(file);
      case "write_onboarding_state":
        file = (args as { state: OnboardingPersistedState }).state;
        corrupt = false;
        return Promise.resolve(undefined);
      case "get_reboot_pending":
        return Promise.resolve(opts.rebootPending ?? false);
      case "mark_reboot_pending":
        marks++;
        return Promise.resolve(undefined);
      default:
        return Promise.reject(new Error(`unexpected IPC: ${cmd}`));
    }
  });

  return {
    get file() {
      return file;
    },
    get marks() {
      return marks;
    },
  };
}

beforeEach(() => {
  invokeMock.mockReset();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("reboot pending", () => {
  it.each([true, false])("getRebootPending returns the backend's answer (%s)", async (pending) => {
    // The file says the opposite: the store must not decide from it.
    mockBackend({
      initialFile: pending ? {} : { rebootPending: RECORD },
      rebootPending: pending,
    });
    expect(await getRebootPending()).toBe(pending);
  });

  it("getRebootPending rejects when the backend can't be reached", async () => {
    mockBackend({ failing: ["get_reboot_pending"] });
    await expect(getRebootPending()).rejects.toThrow();
  });

  it("setRebootPending asks the backend to record it", async () => {
    const backend = mockBackend({});
    await setRebootPending();
    expect(backend.marks).toBe(1);
    expect(backend.file).toBeNull();
  });

  it("setRebootPending swallows a backend failure", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    mockBackend({ failing: ["mark_reboot_pending"] });
    await expect(setRebootPending()).resolves.toBeUndefined();
  });
});

describe("pendingPostInstallApps", () => {
  it("is false without a file", async () => {
    mockBackend({});
    expect(await getPendingPostInstallApps()).toBe(false);
  });

  it("set and clear keep the backend's rebootPending record", async () => {
    const backend = mockBackend({ initialFile: { rebootPending: RECORD } });

    await setPendingPostInstallApps();
    expect(backend.file).toEqual({ rebootPending: RECORD, pendingPostInstallApps: { value: true } });
    expect(await getPendingPostInstallApps()).toBe(true);

    await clearPendingPostInstallApps();
    expect(backend.file).toEqual({ rebootPending: RECORD });
    expect(await getPendingPostInstallApps()).toBe(false);
  });

  it("a stored false flag is not pending, and records pass through unchanged", async () => {
    // Rust stores `value` as a bool; the backend treats a false
    // `rebootPending` as not pending, and the store must keep it as is.
    const notPending = { value: false, bootTimestamp: 1_700_000_000 };
    const backend = mockBackend({
      initialFile: { rebootPending: notPending, pendingPostInstallApps: { value: false } },
    });
    expect(await getPendingPostInstallApps()).toBe(false);

    await setPendingPostInstallApps();
    expect(backend.file).toEqual({ rebootPending: notPending, pendingPostInstallApps: { value: true } });

    await clearPendingPostInstallApps();
    expect(backend.file).toEqual({ rebootPending: notPending });
  });

  it("clear is a no-op when the flag is absent", async () => {
    mockBackend({ initialFile: {} });
    await clearPendingPostInstallApps();
    expect(invokeMock).not.toHaveBeenCalledWith("write_onboarding_state", expect.anything());
  });

  it("a corrupt file reads as empty and is reset", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const backend = mockBackend({ initialFile: { rebootPending: RECORD }, corruptOnRead: true });
    expect(await getPendingPostInstallApps()).toBe(false);
    expect(backend.file).toEqual({});
  });
});
