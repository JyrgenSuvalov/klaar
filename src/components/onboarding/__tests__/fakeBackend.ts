/**
 * In-memory stand-in for the Tauri commands and events the onboarding flow
 * talks to. Tests mock only `@tauri-apps/api/core` and `@tauri-apps/api/event`
 * (the process boundary) and route them here, so the gate, the dialogs and
 * the file-backed onboarding store all run for real.
 *
 * Every response resolves immediately, so `settle()` (one macrotask) is
 * enough for any chain of IPC round-trips to finish.
 */
import { act } from "@testing-library/react";
import { vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import type { FrontendErrorPayload } from "@/generated/ipc/FrontendErrorPayload";
import type { OnboardingPersistedState } from "@/generated/ipc/OnboardingPersistedState";

export interface FakeBackend {
  driverInstalled: boolean;
  driverFilePresent: boolean;
  installedVersion: string | null;
  minVersion: string;
  /** `null` when the app bundles no driver. */
  bundledVersion: string | null;
  /**
   * `onboarding-state.json` as the frontend reads and writes it: `null` when
   * absent, `"corrupt"` when unparseable. The reboot-pending commands don't
   * touch it here; the backend's handling of its `rebootPending` record is
   * tested in Rust.
   */
  onboardingFile: OnboardingPersistedState | null | "corrupt";
  /**
   * What `get_reboot_pending` answers. `mark_reboot_pending` sets it, as the
   * backend's engine flag keeps the answer `true` for the rest of the run.
   */
  rebootPending: boolean;
  /** `mark_reboot_pending` still sets `rebootPending` but rejects, as when the file write fails. */
  markWriteFails: boolean;
  /** Every command invoked, in order. */
  calls: string[];
  /** Payloads received by `report_frontend_error`. */
  reports: FrontendErrorPayload[];
  /** Commands that reject instead of answering. */
  failing: Set<string>;
  /** Rejections for the next `install_driver` calls, in order; empty → success. */
  installErrors: unknown[];
  /** Number of `install_driver` calls. */
  installs: number;
  /**
   * Keep the next `install_driver` call in flight (as while macOS shows its
   * password prompt) until the returned function is called; that function
   * then lets it finish and waits for the frontend to settle.
   */
  holdNextInstall: () => () => Promise<void>;
  /** Rejections for the next `request_reboot` calls, in order; empty → success. */
  rebootErrors: unknown[];
  /** Number of `request_reboot` calls. */
  reboots: number;
  /** Deliver a backend event to the frontend's listeners. */
  emit: (event: string, payload?: unknown) => Promise<void>;
}

type Handler = (event: { event: string; id: number; payload: unknown }) => void;

export function installFakeBackend(initial: Partial<FakeBackend> = {}): FakeBackend {
  const listeners = new Map<string, Set<Handler>>();
  let installHold: Promise<void> | null = null;

  const fake: FakeBackend = {
    driverInstalled: true,
    driverFilePresent: true,
    installedVersion: "1.0.0",
    minVersion: "1.0.0",
    bundledVersion: "1.0.0",
    onboardingFile: null,
    rebootPending: false,
    markWriteFails: false,
    calls: [],
    reports: [],
    failing: new Set(),
    installErrors: [],
    installs: 0,
    rebootErrors: [],
    reboots: 0,
    holdNextInstall: () => {
      let release!: () => void;
      installHold = new Promise<void>((resolve) => {
        release = resolve;
      });
      return async () => {
        release();
        await settle();
      };
    },
    emit: async (event, payload) => {
      act(() => {
        for (const handler of listeners.get(event) ?? []) {
          handler({ event, id: 0, payload });
        }
      });
      await settle();
    },
    ...initial,
  };

  const respond = (cmd: string, args: Record<string, unknown>): unknown => {
    switch (cmd) {
      case "is_driver_installed":
        return fake.driverInstalled;
      case "is_driver_file_present":
        return fake.driverFilePresent;
      case "get_installed_driver_version":
        return fake.installedVersion;
      case "get_min_driver_version":
        return fake.minVersion;
      case "get_bundled_driver_version":
        return fake.bundledVersion;
      case "install_driver":
        fake.installs++;
        if (fake.installErrors.length > 0) throw fake.installErrors.shift();
        fake.driverFilePresent = true;
        fake.installedVersion = fake.bundledVersion;
        return null;
      case "request_reboot":
        fake.reboots++;
        if (fake.rebootErrors.length > 0) throw fake.rebootErrors.shift();
        return null;
      case "get_reboot_pending":
        return fake.rebootPending;
      case "mark_reboot_pending":
        fake.rebootPending = true;
        // The command's `Err(String)` arrives as a bare string.
        // eslint-disable-next-line @typescript-eslint/only-throw-error
        if (fake.markWriteFails) throw "write onboarding state: Permission denied";
        return null;
      case "read_onboarding_state":
        if (fake.onboardingFile === "corrupt") throw new Error("expected value at line 1");
        return structuredClone(fake.onboardingFile);
      case "write_onboarding_state":
        fake.onboardingFile = structuredClone(args.state as OnboardingPersistedState);
        return null;
      case "report_frontend_error":
        fake.reports.push(args.payload as FrontendErrorPayload);
        return null;
      case "get_update_status":
        return { kind: "idle" };
      default:
        throw new Error(`fake backend: unexpected command ${cmd}`);
    }
  };

  vi.mocked(invoke).mockImplementation(((cmd: string, args?: Record<string, unknown>) => {
    fake.calls.push(cmd);
    if (fake.failing.has(cmd)) return Promise.reject(new Error(`${cmd} failed`));
    const answer = () => {
      try {
        return Promise.resolve(respond(cmd, args ?? {}));
      } catch (e) {
        // Tauri rejects with the command's serialized error (e.g.
        // `{ kind: "CopyFailed", … }`), not an Error instance.
        // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
        return Promise.reject(e);
      }
    };
    if (cmd === "install_driver" && installHold) {
      const hold = installHold;
      installHold = null;
      return hold.then(answer);
    }
    return answer();
  }) as typeof invoke);

  vi.mocked(listen).mockImplementation((event: string, handler: Handler) => {
    const set = listeners.get(event) ?? new Set<Handler>();
    set.add(handler);
    listeners.set(event, set);
    return Promise.resolve(() => {
      set.delete(handler);
    });
  });

  return fake;
}

/** Let every pending IPC round-trip and resulting render finish. */
export async function settle(): Promise<void> {
  await act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
}
