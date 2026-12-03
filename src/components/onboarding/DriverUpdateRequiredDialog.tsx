import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ModalShell, ModalHeader, ModalBody, ModalFooter, ModalButton } from "./ModalShell";
import type { InstallError } from "./types";

type Props = {
  installedVersion: string;
  /**
   * Called when `install_driver` resolves successfully. The parent transitions
   * to the `reboot-required` screen on success — the updated bundle does not
   * become an active CoreAudio device until the user reboots.
   */
  onUpdated: () => void;
} & (
  | {
      /** Installed driver is below `MIN_DRIVER_VERSION`; no way to skip. */
      mode: "required";
      minVersion: string;
      onFailure: (err: InstallError) => void;
    }
  | {
      /**
       * Installed driver works, but the app ships a newer one. Failures are
       * shown inline and the user can retry or skip: an optional update must
       * never strand them on the blocking install-failure screen.
       */
      mode: "optional";
      bundledVersion: string;
      onLater: () => void;
    }
);

/**
 * Offers to replace the installed driver with the one shipped in the app.
 * The Update action re-runs `install_driver`, which overwrites the on-disk
 * bundle.
 *
 * - `required`: blocks the main UI when the installed driver is older than
 *   `MIN_DRIVER_VERSION`.
 * - `optional`: the installed driver is compatible but older than the
 *   bundled one (a driver fix without an ABI change); the user may defer.
 */
export function DriverUpdateRequiredDialog(props: Props) {
  const { installedVersion, onUpdated } = props;
  const [updating, setUpdating] = useState(false);
  const [inlineError, setInlineError] = useState<string | null>(null);

  const handleUpdate = async () => {
    if (updating) return;
    setUpdating(true);
    setInlineError(null);
    try {
      await invoke("install_driver");
      onUpdated();
    } catch (raw) {
      const err = normalize(raw);
      if (err.kind === "UserCancelled") {
        return;
      }
      if (props.mode === "required") {
        props.onFailure(err);
      } else {
        console.warn("[DriverUpdateRequiredDialog] optional update failed:", err);
        setInlineError(err.message);
      }
    } finally {
      setUpdating(false);
    }
  };

  return (
    <ModalShell>
      <ModalHeader>Update the Klaar audio driver</ModalHeader>
      <ModalBody>
        {props.mode === "required" ? (
          <p>
            Klaar has an updated audio driver. Your Mac has version{" "}
            <span style={{ color: "var(--color-text-primary)" }}>{installedVersion}</span>; this
            build requires at least{" "}
            <span style={{ color: "var(--color-text-primary)" }}>{props.minVersion}</span>.
          </p>
        ) : (
          <p>
            A newer Klaar audio driver is available with fixes. Your Mac has version{" "}
            <span style={{ color: "var(--color-text-primary)" }}>{installedVersion}</span>; this
            build includes{" "}
            <span style={{ color: "var(--color-text-primary)" }}>{props.bundledVersion}</span>.
          </p>
        )}
        <p className="mt-3">
          You'll be asked for your Mac password once to let macOS replace the driver, then
          restart your Mac to finish.
        </p>
        {inlineError !== null && (
          <div role="alert" className="mt-3" style={{ color: "var(--color-text-primary)" }}>
            <p>The driver couldn't be updated. Your current driver still works.</p>
            {inlineError && (
              <p
                className="mt-1 text-xs break-all"
                style={{ color: "var(--color-text-secondary)" }}
              >
                {inlineError}
              </p>
            )}
          </div>
        )}
      </ModalBody>
      <ModalFooter>
        {props.mode === "optional" && (
          <ModalButton variant="secondary" onClick={props.onLater} disabled={updating}>
            Not Now
          </ModalButton>
        )}
        <ModalButton onClick={handleUpdate} disabled={updating}>
          {updating ? "Updating…" : "Update Driver"}
        </ModalButton>
      </ModalFooter>
    </ModalShell>
  );
}

function normalize(raw: unknown): InstallError {
  if (raw && typeof raw === "object" && "kind" in raw) {
    const e = raw as { kind: string; message?: string };
    switch (e.kind) {
      case "UserCancelled":
        return { kind: "UserCancelled" };
      case "CopyFailed":
        return { kind: "CopyFailed", message: e.message ?? "" };
      // `RestartFailed` / `DeviceNotAppeared` were retired. Unknown kinds
      // fall through to the generic CopyFailed below.
    }
  }
  return { kind: "CopyFailed", message: String(raw) };
}
