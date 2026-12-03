import type { InstallError } from "@/generated/ipc/InstallError";
import type { RebootError } from "@/generated/ipc/RebootError";

/** Map whatever `install_driver` rejected with onto an `InstallError`. */
export function normalizeInstallError(raw: unknown): InstallError {
  if (raw && typeof raw === "object" && "kind" in raw) {
    const e = raw as { kind: string; message?: string };
    switch (e.kind) {
      case "UserCancelled":
        return { kind: "UserCancelled" };
      case "CopyFailed":
        return { kind: "CopyFailed", message: e.message ?? "" };
      default:
        // Surface an unexpected kind verbatim so a backend/frontend
        // mismatch is visible in the dialog instead of a generic message.
        return { kind: "CopyFailed", message: `Unknown error: ${e.kind}` };
    }
  }
  return { kind: "CopyFailed", message: String(raw) };
}

/** Map whatever `request_reboot` rejected with onto a `RebootError`. */
export function normalizeRebootError(raw: unknown): RebootError {
  if (raw && typeof raw === "object" && "kind" in raw) {
    const e = raw as { kind: string; message?: string };
    switch (e.kind) {
      case "UserCancelled":
        return { kind: "UserCancelled" };
      case "OsascriptFailed":
        return { kind: "OsascriptFailed", message: e.message ?? "" };
    }
  }
  return { kind: "OsascriptFailed", message: String(raw) };
}

export type OnboardingScreen =
  | { kind: "install-needed" }
  | { kind: "post-install-apps" }
  // Driver bundle is on disk but CoreAudio hasn't loaded it.
  | { kind: "load-pending" }
  // `retry` says where Try Again goes. Absent → the first-install screen;
  // "update-required" → back to the required-update screen, so a failed
  // update never falls into the first-install flow.
  | { kind: "install-failure"; error: InstallError; retry?: "update-required" }
  | { kind: "update-required" }
  // Installed driver meets `MIN_DRIVER_VERSION` but the app ships a newer one.
  // Optional: the user can update now or defer until the next launch.
  | { kind: "update-available" }
  // Post-install reboot prompt. Backed by the file-based onboarding store
  // (not sessionStorage) because it must survive app quit-and-relaunch but
  // be cleared by a real system reboot. See
  // `store/onboardingPersistedStore.ts`.
  | { kind: "reboot-required" };