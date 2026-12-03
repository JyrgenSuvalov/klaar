import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ModalShell, ModalHeader, ModalBody, ModalFooter, ModalButton } from "./ModalShell";
import { normalizeRebootError } from "./types";

interface Props {
  /** Retry succeeded (driver now enumerable). */
  onDriverReady: () => void;
  /** User clicked "I'll Restart Later". */
  onDismiss: () => void;
}

/**
 * Shown when the gate finds the driver file on disk but CoreAudio hasn't
 * picked it up (e.g. a bundle that survived a crash without coreaudiod
 * re-scanning). A fresh install goes to `RebootRequiredDialog` instead.
 */
export function DriverLoadFallbackDialog({ onDriverReady, onDismiss }: Props) {
  const [restarting, setRestarting] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [toast, setToast] = useState<string | null>(null);

  const handleRestart = async () => {
    if (restarting) return;
    setRestarting(true);
    setToast(null);
    try {
      // System Events restart: starts right away, though another app can
      // still object (e.g. over an unsaved document).
      await invoke("request_reboot");
      // OS is rebooting — nothing more to do.
    } catch (raw) {
      setRestarting(false);
      const e = normalizeRebootError(raw);
      // Another app cancelled the restart: leave the dialog as it was.
      if (e.kind === "UserCancelled") return;
      console.error("[onboarding] request_reboot failed:", e.message);
      setToast("Please restart your Mac via the Apple menu.");
    }
  };

  const handleRetry = async () => {
    if (retrying) return;
    setRetrying(true);
    setToast(null);
    try {
      const installed = await invoke<boolean>("is_driver_installed");
      if (installed) {
        onDriverReady();
        return;
      }
      // Still not enumerable — give the user explicit feedback rather than
      // a silent no-op.
      setToast(
        "Driver still not loaded — try restarting your Mac, or wait a moment and retry.",
      );
    } catch (e) {
      console.warn("[onboarding] is_driver_installed failed:", e);
      setToast("Couldn't check the driver — try again, or restart your Mac.");
    } finally {
      setRetrying(false);
      // Auto-clear so a stale message doesn't sit forever if the user walks
      // away. Mirrors the InstallFailureDialog toast behaviour.
      setTimeout(() => setToast(null), 5000);
    }
  };

  return (
    <ModalShell>
      <ModalHeader>Restart your Mac to finish setting up Klaar</ModalHeader>
      <ModalBody>
        <p>
          The audio driver is installed but hasn't loaded yet. This can usually be fixed by
          restarting your Mac.
        </p>
        {toast && (
          <p className="mt-3" style={{ color: "#fca5a5" }}>
            {toast}
          </p>
        )}
      </ModalBody>
      <ModalFooter>
        <ModalButton variant="ghost" onClick={onDismiss}>
          I'll Restart Later
        </ModalButton>
        <ModalButton variant="secondary" onClick={handleRetry} disabled={retrying}>
          {retrying ? "Checking…" : "Retry"}
        </ModalButton>
        <ModalButton onClick={handleRestart} disabled={restarting}>
          {restarting ? "Restarting…" : "Restart Now"}
        </ModalButton>
      </ModalFooter>
    </ModalShell>
  );
}
