import { useCallback, useEffect, useState } from "react";
import { DriverInstallDialog } from "./DriverInstallDialog";
import { DriverLoadFallbackDialog } from "./DriverLoadFallbackDialog";
import { InstallFailureDialog } from "./InstallFailureDialog";
import { ConfigureConferencingAppsScreen } from "./ConfigureConferencingAppsScreen";
import { DriverUpdateRequiredDialog } from "./DriverUpdateRequiredDialog";
import { RebootRequiredDialog } from "./RebootRequiredDialog";
import { clearPersistedScreen, persistScreen } from "./persistence";
import {
  clearPendingPostInstallApps,
  setPendingPostInstallApps,
  setRebootPending,
} from "@/store/onboardingPersistedStore";
import type { InstallError } from "@/generated/ipc/InstallError";
import type { OnboardingScreen } from "./types";

interface Props {
  /**
   * The screen the enumeration gate currently decides on. The surface moves
   * through its own screens (failure, retry, reboot prompt) from there, and
   * switches to this one whenever the gate's decision changes.
   */
  gateScreen: OnboardingScreen;
  /**
   * Called when the onboarding flow completes and the user should be dropped
   * into the main UI. The gate re-evaluates regardless, so dismissal is
   * idempotent — the gate will re-trigger if the driver isn't actually there.
   */
  onDismiss: () => void;
  /**
   * Called with `true` when the user starts `install_driver` and `false`
   * when it resolves, so the gate can hold its screen meanwhile.
   */
  onInstallingChange?: (installing: boolean) => void;
  /** For the update-required and update-available screens. */
  installedVersion?: string | null;
  minVersion?: string;
  /** For the update-available screen: version of the driver shipped in the app. */
  bundledVersion?: string | null;
}

/**
 * The gate decision a screen stands for. An install failure is the screen
 * its Try Again returns to: the gate never decides on a failure itself, so
 * a failure restored from sessionStorage, followed by the gate deciding the
 * install is still needed, is no change and the failure stays up.
 */
function gateDecision(screen: OnboardingScreen): OnboardingScreen["kind"] {
  return screen.kind === "install-failure" ? (screen.retry ?? "install-needed") : screen.kind;
}

/**
 * State machine owner for the onboarding / repair surface.
 *
 * Screens:
 *   install-needed   — first-launch install prompt
 *   post-install-apps — configure-conferencing-apps screen
 *   load-pending     — driver on disk, not enumerable
 *   install-failure  — CopyFailed dialog
 *   update-required  — MIN_DRIVER_VERSION gate
 *   update-available — optional update to the newer driver shipped in the app
 *   reboot-required  — post-install reboot prompt; backed by file-store, not
 *                      sessionStorage
 *
 * Transitions are transient state — no Zustand for the in-memory machine,
 * but `reboot-required` writes through to `store/onboardingPersistedStore`
 * so it survives quit-and-relaunch.
 */
export function OnboardingSurface({
  gateScreen,
  onDismiss,
  onInstallingChange,
  installedVersion,
  minVersion,
  bundledVersion,
}: Props) {
  const [screen, setScreen] = useState<OnboardingScreen>(gateScreen);

  // Follow the gate when its decision changes (e.g. it finds a pending
  // reboot behind a restored install failure); otherwise keep the surface's
  // own screen, so a re-evaluation that lands on the same decision doesn't
  // undo a local transition such as install-needed → install-failure. The
  // gate holds still while an install is in flight (`onInstallingChange`).
  const [followedGateScreen, setFollowedGateScreen] = useState(gateScreen);
  const [followCount, setFollowCount] = useState(0);
  if (gateDecision(gateScreen) !== gateDecision(followedGateScreen)) {
    setFollowedGateScreen(gateScreen);
    setScreen(gateScreen);
    setFollowCount((n) => n + 1);
  }
  // After following, sessionStorage must hold the new screen (or nothing),
  // not the one it replaced: a webview reload rehydrates whatever is there
  // and skips the gate's first check, so a stale failure would come back.
  // Not on mount — the gate's first screen is already what's persisted, or
  // recomputed on the next reload.
  useEffect(() => {
    if (followCount === 0) return;
    clearPersistedScreen();
    persistScreen(followedGateScreen);
  }, [followCount, followedGateScreen]);

  // Wrap setScreen so every transition keeps sessionStorage in sync.
  // `persistScreen` writes only for terminal screens; `clearPersistedScreen`
  // is called explicitly on transitions out of those (Try Again, success),
  // so a webview reload mid-onboarding doesn't lose an actionable error.
  const setScreenAndPersist = useCallback((next: OnboardingScreen) => {
    persistScreen(next);
    setScreen(next);
  }, []);

  // Defensive double-clear on every dismiss path — the gate also clears on
  // transition to "main", but emitting it here means surface correctness
  // doesn't depend on parent semantics.
  const dismissAndClear = useCallback(() => {
    clearPersistedScreen();
    onDismiss();
  }, [onDismiss]);

  // Post-install: write the file-backed reboot-pending flag, then transition
  // to the reboot prompt — the user must reboot before Klaar Virtual Mic
  // becomes an active CoreAudio device.
  //
  // First-install vs update split:
  //   - First-install also sets `pendingPostInstallApps`, so the enumeration
  //     gate routes the user through the conferencing-apps screen exactly
  //     once after they come back from the reboot. Without this flag the
  //     screen is unreachable (the rebootPending auto-clear lands the user
  //     on main UI directly).
  //   - The update path skips `pendingPostInstallApps` — repeat users have
  //     already configured their apps and don't need the screen again.
  const handleFirstInstallSuccess = () => {
    clearPersistedScreen();
    // Sequential, NOT parallel: both helpers do read-modify-write on the same
    // `onboarding-state.json` (one in the backend, one here). Firing them as
    // two concurrent `void`s races — each reads the file before the other
    // writes, and the slower writer clobbers the faster one's key. If
    // `pendingPostInstallApps` is the one lost, after reboot
    // the flag is missing, the user lands on main UI directly, and the
    // conferencing-apps screen is silently skipped. The whole IIFE is still
    // fire-and-forget — a write failure logs inside the store, the dialog
    // still renders, and the user clicking Later/Reboot re-attempts.
    void (async () => {
      await setRebootPending();
      await setPendingPostInstallApps();
    })();
    setScreenAndPersist({ kind: "reboot-required" });
  };
  const handleUpdateSuccess = () => {
    clearPersistedScreen();
    void setRebootPending();
    setScreenAndPersist({ kind: "reboot-required" });
  };
  // Done on the conferencing-apps screen: clear the one-shot flag, then
  // dismiss as normal. Failure is best-effort — if the disk write fails the
  // user just sees the screen once more on next launch, which is benign.
  const handlePostInstallAppsDone = () => {
    void clearPendingPostInstallApps();
    dismissAndClear();
  };
  const handleFailure = (error: InstallError) =>
    setScreenAndPersist({ kind: "install-failure", error });
  // A failed required update retries as an update: routing it through
  // `install-needed` would run the first-install success path and send an
  // existing user through the conferencing-apps setup after the reboot.
  const handleUpdateFailure = (error: InstallError) =>
    setScreenAndPersist({ kind: "install-failure", error, retry: "update-required" });
  const handleRetryAfterFailure = (retry: "update-required" | undefined) => {
    // Clear before transitioning so a remount during the transient
    // retry-screen render doesn't rehydrate the just-cleared failure.
    clearPersistedScreen();
    setScreenAndPersist(retry ? { kind: retry } : { kind: "install-needed" });
  };

  switch (screen.kind) {
    case "install-needed":
      return (
        <DriverInstallDialog
          onSuccess={handleFirstInstallSuccess}
          onFailure={handleFailure}
          onInstallingChange={onInstallingChange}
        />
      );

    case "post-install-apps":
      return <ConfigureConferencingAppsScreen onDone={handlePostInstallAppsDone} />;

    case "load-pending":
      return (
        <DriverLoadFallbackDialog onDriverReady={dismissAndClear} onDismiss={dismissAndClear} />
      );

    case "install-failure":
      return (
        <InstallFailureDialog
          error={screen.error}
          onTryAgain={() => handleRetryAfterFailure(screen.retry)}
        />
      );

    case "update-required":
      // The update routes through `install_driver` and so inherits the
      // reboot-required transition automatically. On success we set
      // the file-backed flag and render the reboot prompt rather than
      // immediately dismissing to the main UI. The update path uses
      // `handleUpdateSuccess` (no `pendingPostInstallApps`) — repeat users
      // already configured their apps the first time around.
      return (
        <DriverUpdateRequiredDialog
          mode="required"
          installedVersion={installedVersion ?? "unknown"}
          minVersion={minVersion ?? "required"}
          onUpdated={handleUpdateSuccess}
          onFailure={handleUpdateFailure}
          onInstallingChange={onInstallingChange}
        />
      );

    case "update-available":
      // Same install → reboot-required path as update-required; "Not Now"
      // dismisses and the gate holds the offer back until the next launch.
      // Failures stay inside the dialog (no install-failure screen), so the
      // user can always retry or skip.
      return (
        <DriverUpdateRequiredDialog
          mode="optional"
          installedVersion={installedVersion ?? "unknown"}
          bundledVersion={bundledVersion ?? "newer"}
          onLater={dismissAndClear}
          onUpdated={handleUpdateSuccess}
          onInstallingChange={onInstallingChange}
        />
      );

    case "reboot-required":
      return <RebootRequiredDialog onLater={dismissAndClear} />;
  }
}
