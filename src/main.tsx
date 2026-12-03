// Bootstrap entry point. The `Root` component lives here because this file
// is also the React-DOM mount site — splitting it out would buy nothing
// (HMR doesn't apply to the bootstrap module either way).
/* eslint-disable react-refresh/only-export-components */
import React, { useEffect } from "react";
import ReactDOM from "react-dom/client";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import App from "./App";
import { EnumerationGate } from "./components/onboarding/EnumerationGate";
import { AboutDialog } from "./components/AboutDialog";
import { AppErrorBoundary } from "./components/AppErrorBoundary";
import { UpdateResultDialog } from "./components/updates/UpdateResultDialog";
import { useAboutStore } from "./store/aboutStore";
import type { UpdateStatus } from "./generated/ipc/UpdateStatus";
import { UPDATE_CHECK_ENABLED } from "./lib/updateCheck";
import { useUpdateResultDialogStore } from "./store/updateResultDialogStore";
import "./index.css";

/** Mirrors `update_check::UPDATE_MANUAL_RESULT_EVENT` on the Rust side. */
const UPDATE_MANUAL_RESULT_EVENT = "update_manual_result";

/**
 * Tree-root mount: the `<EnumerationGate>` decides between the onboarding
 * surface and the main `<App>`, while `<AboutDialog>` is mounted as a
 * sibling so its Radix portal layers above any active `ModalShell`. All of
 * it sits under an `<AppErrorBoundary>` (which adds no DOM, so layering is
 * unaffected) so a render throw anywhere shows a fallback instead of a
 * blank window.
 * The tray-driven open event is also subscribed at this top level so it
 * survives every gate transition.
 */
function Root() {
  const openAbout = useAboutStore((s) => s.openAbout);

  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    void listen("klaar://about-requested", () => {
      openAbout();
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, [openAbout]);

  // Manual-update-check result dialog: subscribe to `update_manual_result`
  // (sibling of the existing `update_status` channel — see
  // `src-tauri/src/update_check.rs`). Only manual triggers (T5) emit on this
  // channel; background terminals (T1 / T3) stay silent. The store's
  // `show()` swaps the payload in place when a new event arrives, satisfying
  // the rapid-click coalescing rule.
  useEffect(() => {
    if (!UPDATE_CHECK_ENABLED) return;
    let cancelled = false;
    let unlisten: UnlistenFn | null = null;
    void listen<UpdateStatus>(UPDATE_MANUAL_RESULT_EVENT, (event) => {
      // Defensive narrowing — Rust only emits terminal variants, but the
      // shared `UpdateStatus` type covers `Idle` / `Checking` too. Drop
      // anything that isn't a terminal so the dialog never mounts on a
      // non-terminal payload.
      const payload = event.payload;
      if (
        payload.kind === "up_to_date" ||
        payload.kind === "available" ||
        payload.kind === "error"
      ) {
        useUpdateResultDialogStore
          .getState()
          .show(payload);
      }
    }).then((fn) => {
      if (cancelled) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  return (
    <AppErrorBoundary>
      <EnumerationGate>
        <App />
      </EnumerationGate>
      <AboutDialog />
      <UpdateResultDialog />
    </AppErrorBoundary>
  );
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <Root />
  </React.StrictMode>,
);
